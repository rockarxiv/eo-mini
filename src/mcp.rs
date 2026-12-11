//! `eom mcp`: the stdio MCP server an agent session talks to (plan §6).
//!
//! It starts quickly: no migrations, and the store is opened per call. In a
//! repository EO Mini isn't set up in, only `project_status` is offered, and it
//! says how to set up. While it runs, it starts due jobs every few seconds, so
//! jobs that wait (a delayed cleanup) start without anyone calling.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::Result;
use rmcp::handler::server::router::tool::ToolRouter;
use rmcp::handler::server::wrapper::Parameters;
use rmcp::model::{
    CallToolResult, Implementation, InitializeRequestParams, InitializeResult, ServerCapabilities,
    ServerConfig,
};
use rmcp::service::RequestContext;
use rmcp::{
    ErrorData as McpError, RoleServer, ServerHandler, ServiceExt, tool, tool_handler, tool_router,
};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::engine::{Engine, NewItem};
use crate::proc;
use crate::project::{Found, Project};

/// How often a running `eom mcp` starts jobs that came due.
pub const TICK_EVERY: Duration = Duration::from_secs(5);

const INSTRUCTIONS: &str = "EO Mini runs work items through the project's pipeline (eom/pipelines/). \
Create an item with item_create, follow it with item_detail or project_status, and cancel it with item_cancel. \
EO Mini runs script steps itself; person steps wait for the person, who answers with `eom decide <id> <result>`. \
Pass the person's own words as `quote` when you cancel for them.";

#[derive(Debug, Deserialize, JsonSchema)]
pub struct ItemCreateParams {
    /// One line saying what the item is for.
    pub title: String,
    /// More detail, if any.
    #[serde(default)]
    pub body: Option<String>,
    /// The pipeline's file name without .yaml. Defaults to project.yaml's default_pipeline.
    #[serde(default)]
    pub pipeline: Option<String>,
    /// Any string unique to this request; repeating a call with the same one returns the item made the first time.
    #[serde(default)]
    pub request_id: Option<String>,
    /// Keys of items this one waits on (from phase 2).
    #[serde(default)]
    pub blocked_by: Vec<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct ItemKeyParams {
    /// The item's key, like EOM-12.
    pub key: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct ItemCancelParams {
    /// The item's key, like EOM-12.
    pub key: String,
    /// Why it's cancelled, in a few words.
    #[serde(default)]
    pub reason: Option<String>,
    /// The person's own words asking for the cancel, quoted exactly.
    #[serde(default)]
    pub quote: Option<String>,
}

#[derive(Clone)]
pub struct Server {
    cwd: PathBuf,
    eom_bin: PathBuf,
    host: Option<proc::Info>,
    driver: Arc<Mutex<Option<String>>>,
    set_up: bool,
    tool_router: ToolRouter<Server>,
}

fn result(r: Result<Value>) -> Result<CallToolResult, McpError> {
    Ok(match r {
        Ok(v) => CallToolResult::structured(v),
        Err(e) => CallToolResult::structured_error(json!({ "error": format!("{e:#}") })),
    })
}

#[tool_router(router = tool_router)]
impl Server {
    pub fn new(cwd: PathBuf, eom_bin: PathBuf) -> Server {
        let set_up = matches!(Project::find(&cwd), Found::Project(_));
        let mut tool_router = Self::tool_router();
        if !set_up {
            for t in ["item_create", "item_cancel", "item_detail"] {
                tool_router.remove_route(t);
            }
        }
        Server {
            cwd,
            eom_bin,
            host: proc::host_session(),
            driver: Arc::new(Mutex::new(None)),
            set_up,
            tool_router,
        }
    }

    fn engine(&self) -> Result<Engine> {
        Engine::open(
            crate::commands::require_project(&self.cwd)?,
            self.eom_bin.clone(),
        )
    }

    /// Runs `f` on a fresh engine, off the async thread, after a tick.
    async fn with_engine<F>(&self, f: F) -> Result<CallToolResult, McpError>
    where
        F: FnOnce(&Server, &Engine) -> Result<Value> + Send + 'static,
    {
        let me = self.clone();
        let out = tokio::task::spawn_blocking(move || -> Result<Value> {
            let engine = me.engine()?;
            let _ = engine.tick();
            f(&me, &engine)
        })
        .await
        .map_err(|e| McpError::internal_error(format!("the call stopped: {e}"), None))?;
        result(out)
    }

    fn driver_id(&self, engine: &Engine) -> Result<String> {
        let mut d = self.driver.lock().expect("driver lock");
        if let Some(id) = d.as_ref() {
            return Ok(id.clone());
        }
        let id = engine.register_driver(self.host.as_ref())?;
        *d = Some(id.clone());
        Ok(id)
    }

    #[tool(
        name = "item_create",
        description = "Create a work item and start it on its pipeline. Returns its key and what it waits on.",
        annotations(
            destructive_hint = false,
            idempotent_hint = false,
            open_world_hint = false
        )
    )]
    async fn item_create(
        &self,
        Parameters(p): Parameters<ItemCreateParams>,
    ) -> Result<CallToolResult, McpError> {
        self.with_engine(move |me, engine| {
            let driver = me.driver_id(engine).ok();
            let created = engine.create_item(&NewItem {
                title: p.title,
                body: p.body.unwrap_or_default(),
                pipeline: p.pipeline,
                request_id: p.request_id,
                blocked_by: p.blocked_by,
                driver_id: driver,
            })?;
            Ok(serde_json::to_value(created)?)
        })
        .await
    }

    #[tool(
        name = "item_cancel",
        description = "Cancel an open item. Its work stops, and its cleanup archives the worktree under refs/eom/archive/ before removing it.",
        annotations(
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        )
    )]
    async fn item_cancel(
        &self,
        Parameters(p): Parameters<ItemCancelParams>,
    ) -> Result<CallToolResult, McpError> {
        self.with_engine(move |_, engine| {
            let c = engine.cancel_item(&p.key, p.reason.as_deref(), p.quote.as_deref())?;
            Ok(serde_json::to_value(c)?)
        })
        .await
    }

    #[tool(
        name = "item_detail",
        description = "One item: its step, what it waits on, how it got there, its jobs and its archives.",
        annotations(read_only_hint = true, open_world_hint = false)
    )]
    async fn item_detail(
        &self,
        Parameters(p): Parameters<ItemKeyParams>,
    ) -> Result<CallToolResult, McpError> {
        self.with_engine(move |_, engine| Ok(serde_json::to_value(engine.detail(&p.key)?)?))
            .await
    }

    #[tool(
        name = "project_status",
        description = "The project's open items, the decisions waiting for the person, recently ended items and running jobs.",
        annotations(read_only_hint = true, open_world_hint = false)
    )]
    async fn project_status(&self) -> Result<CallToolResult, McpError> {
        if !self.set_up {
            let msg = match Project::find(&self.cwd) {
                Found::NotARepo(_) => "This folder isn't in a git repository. EO Mini works in a git repository: open the agent session in one.".to_string(),
                Found::Broken(_, file, e) => format!("{} can't be read ({e}). Fix it, then restart the agent session.", file.display()),
                _ => "EO Mini isn't set up in this repository. Run `eom init` in it, commit eom/, then restart the agent session.".to_string(),
            };
            return result(Ok(json!({ "set_up": false, "message": msg })));
        }
        self.with_engine(|_, engine| {
            let mut v = serde_json::to_value(engine.status()?)?;
            v["set_up"] = json!(true);
            Ok(v)
        })
        .await
    }
}

#[tool_handler(router = self.tool_router)]
impl ServerHandler for Server {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
            .with_server_info(Implementation::new("eom", crate::VERSION))
            .with_instructions(INSTRUCTIONS)
    }

    async fn initialize(
        &self,
        request: InitializeRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<InitializeResult, McpError> {
        context.peer.set_peer_info(request.clone());
        self.negotiate_initialize(&request)
    }
}

/// Serves MCP on stdin and stdout until the client goes away.
pub fn serve(cwd: PathBuf, eom_bin: PathBuf) -> Result<()> {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    rt.block_on(async move {
        let server = Server::new(cwd, eom_bin);
        if server.set_up {
            let ticker = server.clone();
            tokio::spawn(async move {
                loop {
                    tokio::time::sleep(TICK_EVERY).await;
                    let s = ticker.clone();
                    let _ = tokio::task::spawn_blocking(move || {
                        if let Ok(e) = s.engine() {
                            let _ = e.tick();
                        }
                    })
                    .await;
                }
            });
        }
        let service = server.serve(rmcp::transport::stdio()).await?;
        service.waiting().await?;
        Ok::<(), anyhow::Error>(())
    })
}
