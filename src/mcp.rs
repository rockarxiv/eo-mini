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
    CallToolResult, Implementation, InitializeRequestParams, InitializeResult, RequestMetaObject,
    ServerCapabilities, ServerConfig,
};
use rmcp::service::RequestContext;
use rmcp::{
    ErrorData as McpError, RoleServer, ServerHandler, ServiceExt, tool, tool_handler, tool_router,
};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::engine::{Engine, NewItem};
use crate::hosts;
use crate::orders::{Host, NextOpts};
use crate::proc;
use crate::project::{Found, Project};
use crate::registry::Via;

/// How often a running `eom mcp` starts jobs that came due.
pub const TICK_EVERY: Duration = Duration::from_secs(5);

const INSTRUCTIONS: &str = "EO Mini runs work items through the project's pipeline (eom/pipelines/). \
Create an item with item_create, then call next and do what its answer says, following its rule, until it says idle or tells you to stop. \
next hands out orders: spawn a subagent with the prompt it gives, word for word, and don't do the work yourself. \
Workers use brief, submit, ask and heartbeat with the order token in their prompt. \
When next says needs_person, ask the person and call decide only with their own words, quoted; never answer for them. \
The one exception is a failed job that next offers with agent_may_decide: judge it first and answer with agent_decide (retry, rework, or ask_person with your reason). \
Follow items with item_detail or project_status, and cancel one with item_cancel, passing the person's words as quote.";

#[derive(Debug, Deserialize, JsonSchema)]
pub struct ItemCreateParams {
    /// One line saying what the item is for.
    pub title: String,
    /// More detail, if any.
    #[serde(default)]
    pub body: Option<String>,
    /// The pipeline's file name without .yaml. Defaults to the repository's default_pipeline.
    #[serde(default)]
    pub pipeline: Option<String>,
    /// Any string unique to this request; repeating a call with the same one returns the item made the first time.
    #[serde(default)]
    pub request_id: Option<String>,
    /// Keys of items this one waits on, in any repository of the project.
    #[serde(default)]
    pub blocked_by: Vec<String>,
    /// The repository the item is worked in, by its name in the project. Needed when the project has more than one; project_status lists them.
    #[serde(default)]
    pub repo: Option<String>,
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

#[derive(Debug, Deserialize, JsonSchema)]
pub struct NextParams {
    /// Drive only this item, like EOM-12. Leave it out to drive every item this session owns.
    #[serde(default)]
    pub item: Option<String>,
    /// Take the item over even though another live agent session has a worker on it. Only when the person asks.
    #[serde(default)]
    pub force: bool,
    /// "watcher" only for the Codex scheduled tick, which carries on items whose chat is gone or that were parked for it. Leave it out in a chat.
    #[serde(default)]
    pub driver: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct ParkParams {
    /// The item to park, like EOM-12.
    pub item: String,
    /// The person's own words asking for it, quoted.
    pub quote: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct TokenParams {
    /// The order token from your prompt, like t_ab12cd34ef56.1.
    pub order_token: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct SubmitParams {
    /// The order token from your prompt, like t_ab12cd34ef56.1.
    pub order_token: String,
    /// Your answer, matching the answer_schema that brief gave you.
    pub answer: Value,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct AskParams {
    /// The order token from your prompt, like t_ab12cd34ef56.1.
    pub order_token: String,
    /// The question for the person, in plain sentences, with what they need to answer it.
    pub question: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct ReleaseParams {
    /// The token of the order to give back, like t_ab12cd34ef56.1.
    pub order_token: String,
    /// Why, in a few words, like "worker finished without submitting".
    #[serde(default)]
    pub reason: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct DecideParams {
    /// The decision_id that next gave you.
    pub decision_id: String,
    /// The result the person chose, one of the decision's results.
    pub result: String,
    /// What the person said to pass on, such as their answer to a worker's question.
    #[serde(default)]
    pub answer: Option<String>,
    /// The person's own words choosing this, quoted exactly.
    pub quote: String,
    /// Only with `allow_finding`, and only when the person separately said
    /// yes to allowing the finding for every later item too: EO Mini adds it
    /// to eom/allowed-findings.yaml, which the person then commits.
    #[serde(default)]
    pub allow_for_future_items: Option<bool>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct AgentDecideParams {
    /// The decision_id that next gave you with agent_may_decide.
    pub decision_id: String,
    /// Your judgment: retry, rework or ask_person, and only one that agent_may_decide.results lists.
    pub result: String,
    /// Why: what you read in the failure and why it leads to this result. Kept in the item's log for the person.
    pub reason: String,
}

#[derive(Clone)]
pub struct Server {
    cwd: PathBuf,
    eom_bin: PathBuf,
    host: Option<proc::Info>,
    driver: Arc<Mutex<Option<String>>>,
    /// This process's watcher driver, once a scheduled tick called next as one.
    watcher: Arc<Mutex<Option<String>>>,
    client: Arc<Mutex<Option<String>>>,
    /// This run's row in `host_runs`, once the client has said hello.
    run: Arc<Mutex<Option<String>>>,
    set_up: bool,
    /// Started by EO Mini's Claude Code plugin, whose agents it can name.
    plugin: bool,
    /// The repository has EO Mini's Codex agent files.
    codex_agents: bool,
    /// The repository's top, when the session started in a folder below it.
    wrong_folder: Option<PathBuf>,
    /// How the session found its project, when it found one (plan §3).
    via: Option<Via>,
    /// Why the project EOM_PROJECT or --project names can't be used.
    named_problem: Option<String>,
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
    /// A server for a session started in `cwd`; `project` is `--project`.
    pub fn new(cwd: PathBuf, eom_bin: PathBuf, project: Option<&str>) -> Server {
        let (found, via) = Project::find_for_session(&cwd, project);
        let set_up = matches!(found, Found::Project(_));
        // A project named by EOM_PROJECT, --project or a home folder is
        // worked in through its repository, wherever the session started.
        let named = matches!(via, Some(Via::Env | Via::Flag | Via::HomeFolder));
        let named_problem = match (&found, via) {
            (Found::Project(_), _) => None,
            (Found::NotARepo(e), Some(v @ (Via::Env | Via::Flag))) => Some(format!(
                "The project {} can't be used: {e}. `eom project list` shows the projects; fix the name, then restart the agent session.",
                v.describe()
            )),
            (_, Some(v @ (Via::Env | Via::Flag))) => Some(format!(
                "The project {} isn't usable yet. Run `eom doctor` in its repository, then restart the agent session.",
                v.describe()
            )),
            _ => None,
        };
        let cwd = match (&found, named) {
            (Found::Project(p), true) => p.repo.toplevel.clone(),
            _ => cwd,
        };
        let wrong_folder = match &found {
            Found::Project(_) if named => None,
            Found::Project(p) => {
                let top = &p.repo.toplevel;
                let real = |d: &std::path::Path| crate::paths::canonical(d).ok();
                (real(&cwd) != real(top)).then(|| top.clone())
            }
            _ => None,
        };
        let codex_agents = match &found {
            Found::Project(p) => crate::codex::agents_installed(&p.repo.toplevel),
            _ => false,
        };
        let mut tool_router = Self::tool_router();
        if !set_up {
            for t in [
                "item_create",
                "item_cancel",
                "item_detail",
                "next",
                "brief",
                "submit",
                "ask",
                "heartbeat",
                "release",
                "decide",
                "agent_decide",
                "poll",
                "item_park",
            ] {
                tool_router.remove_route(t);
            }
        }
        Server {
            cwd,
            eom_bin,
            host: proc::host_session(),
            driver: Arc::new(Mutex::new(None)),
            watcher: Arc::new(Mutex::new(None)),
            client: Arc::new(Mutex::new(None)),
            run: Arc::new(Mutex::new(None)),
            set_up,
            plugin: crate::claude::from_plugin(),
            codex_agents,
            wrong_folder,
            via: if set_up { via } else { None },
            named_problem,
            tool_router,
        }
    }

    fn engine(&self) -> Result<Engine> {
        let mut project = crate::commands::require_project(&self.cwd)?;
        if let Some(via) = self.via {
            project.set_via(via);
        }
        Engine::open(project, self.eom_bin.clone())
    }

    /// Runs `f` on a fresh engine, off the async thread, after a tick, and
    /// counts the call as `tool`'s in this run's `host_runs` row.
    async fn with_engine<F>(
        &self,
        tool: &'static str,
        meta: Option<RequestMetaObject>,
        f: F,
    ) -> Result<CallToolResult, McpError>
    where
        F: FnOnce(&Server, &Engine) -> Result<Value> + Send + 'static,
    {
        let me = self.clone();
        let out = tokio::task::spawn_blocking(move || -> Result<Value> {
            let engine = me.engine()?;
            me.note_call(&engine, tool, meta.as_ref());
            let _ = engine.tick();
            f(&me, &engine)
        })
        .await
        .map_err(|e| McpError::internal_error(format!("the call stopped: {e}"), None))?;
        result(out)
    }

    /// Records the call for `eom hosts`. Never fails the call.
    fn note_call(&self, engine: &Engine, tool: &str, meta: Option<&RequestMetaObject>) {
        let run = self.run.lock().expect("run lock").clone();
        if let Some(run) = run {
            let keys = meta.map(|m| hosts::meta_keys(&m.0.0)).unwrap_or_default();
            let _ = engine.record_host_call(&run, tool, &keys);
        }
    }

    /// Records this run once the client has said who it is, and probes the
    /// network on a thread of its own so the handshake stays quick.
    fn start_host_run(&self, hello: hosts::Hello) {
        if !self.set_up {
            return;
        }
        let Ok(engine) = self.engine() else { return };
        let Ok(id) = engine.record_host_run(&hello, self.host.as_ref()) else {
            return;
        };
        *self.run.lock().expect("run lock") = Some(id.clone());
        let me = self.clone();
        std::thread::spawn(move || {
            let network = hosts::probe_network();
            if let Ok(engine) = me.engine() {
                let _ = engine.record_host_network(&id, &network);
            }
        });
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

    fn watcher_id(&self, engine: &Engine) -> Result<String> {
        let mut w = self.watcher.lock().expect("watcher lock");
        if let Some(id) = w.as_ref() {
            return Ok(id.clone());
        }
        let id = engine.register_watcher()?;
        *w = Some(id.clone());
        Ok(id)
    }

    fn host(&self) -> Host {
        Host::from_client(self.client.lock().expect("client lock").as_deref())
            .with_plugin(self.plugin)
            .with_codex_agents(self.codex_agents)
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
        meta: RequestMetaObject,
    ) -> Result<CallToolResult, McpError> {
        self.with_engine("item_create", Some(meta), move |me, engine| {
            let driver = me.driver_id(engine).ok();
            let created = engine.create_item(&NewItem {
                title: p.title,
                body: p.body.unwrap_or_default(),
                pipeline: p.pipeline,
                request_id: p.request_id,
                blocked_by: p.blocked_by,
                driver_id: driver,
                repo: p.repo,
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
        self.with_engine("item_cancel", None, move |_, engine| {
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
        self.with_engine("item_detail", None, move |_, engine| {
            Ok(serde_json::to_value(engine.detail(&p.key)?)?)
        })
        .await
    }

    #[tool(
        name = "project_status",
        description = "The project's open items, the decisions waiting for the person, recently ended items and running jobs.",
        annotations(read_only_hint = true, open_world_hint = false)
    )]
    async fn project_status(&self, meta: RequestMetaObject) -> Result<CallToolResult, McpError> {
        if !self.set_up {
            if let Some(msg) = &self.named_problem {
                return result(Ok(json!({ "set_up": false, "message": msg })));
            }
            let msg = match Project::find(&self.cwd) {
                Found::NotARepo(_) => "This folder isn't in a git repository. EO Mini works in a git repository: open the agent session in one.".to_string(),
                Found::Broken(_, file, e) => format!("{} can't be read ({e}). Fix it, then restart the agent session.", file.display()),
                _ => "EO Mini isn't set up in this repository. Run `eom init` in it, commit eom/, then restart the agent session.".to_string(),
            };
            return result(Ok(json!({ "set_up": false, "message": msg })));
        }
        self.with_engine("project_status", Some(meta), |_, engine| {
            let mut v = serde_json::to_value(engine.status()?)?;
            v["set_up"] = json!(true);
            Ok(v)
        })
        .await
    }

    #[tool(
        name = "next",
        description = "What to do next for the items this session drives: a worker to spawn, a question for the person, or what each item waits on. Follow the rule in the answer. Never waits.",
        annotations(
            destructive_hint = false,
            idempotent_hint = false,
            open_world_hint = false
        )
    )]
    async fn next(
        &self,
        Parameters(p): Parameters<NextParams>,
        meta: RequestMetaObject,
    ) -> Result<CallToolResult, McpError> {
        self.with_engine("next", Some(meta), move |me, engine| {
            if let Some(top) = &me.wrong_folder {
                return Ok(json!({
                    "kind": "wrong_folder",
                    "contract": crate::contract::CONTRACT,
                    "top": top,
                    "rule": format!(
                        "This session started in {}, a folder inside the repository, so workers can't reach the item worktrees in {}/.eom/worktrees. Tell the person to restart the session in {}. Don't drive items from here.",
                        me.cwd.display(),
                        top.display(),
                        top.display()
                    ),
                }));
            }
            let watcher = match p.driver.as_deref() {
                None | Some("") => false,
                Some("watcher") => true,
                Some(other) => anyhow::bail!(
                    "driver can only be \"watcher\" (for the scheduled tick), not \"{other}\"; leave it out in a chat"
                ),
            };
            let driver = if watcher {
                me.watcher_id(engine)?
            } else {
                me.driver_id(engine)?
            };
            engine.next(
                &driver,
                &NextOpts {
                    item: p.item.as_deref(),
                    force: p.force,
                    host: me.host(),
                    watcher,
                },
            )
        })
        .await
    }

    #[tool(
        name = "poll",
        description = "For the Codex scheduled tick: runs EO Mini's due checks and jobs and says whether there's work for the tick. Never waits. With no work, stop.",
        annotations(
            destructive_hint = false,
            idempotent_hint = false,
            open_world_hint = true
        )
    )]
    async fn poll(&self, meta: RequestMetaObject) -> Result<CallToolResult, McpError> {
        self.with_engine("poll", Some(meta), |_, engine| engine.poll_for_watcher())
            .await
    }

    #[tool(
        name = "item_park",
        description = "Lets the scheduled tick carry an item on while this chat is open, on the person's words (\"keep going on EOM-12 while I'm away\"). The item stays this chat's; call next with its item to take it back.",
        annotations(
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        )
    )]
    async fn item_park(
        &self,
        Parameters(p): Parameters<ParkParams>,
        meta: RequestMetaObject,
    ) -> Result<CallToolResult, McpError> {
        self.with_engine("item_park", Some(meta), move |me, engine| {
            let driver = me.driver_id(engine).ok();
            engine.park_for_watcher(driver.as_deref(), &p.item, &p.quote)
        })
        .await
    }

    #[tool(
        name = "brief",
        description = "For a worker: the instructions for your order, why the item is here, where to work and the shape of the answer. Call it first.",
        annotations(read_only_hint = true, open_world_hint = false)
    )]
    async fn brief(
        &self,
        Parameters(p): Parameters<TokenParams>,
    ) -> Result<CallToolResult, McpError> {
        self.with_engine("brief", None, move |_, engine| engine.brief(&p.order_token))
            .await
    }

    #[tool(
        name = "submit",
        description = "For a worker: record your answer to your order. EO Mini checks it against the answer schema and moves the item on; for a step that verifies its work, EO Mini first commits the worktree with your commit message and runs the project's checks on that commit.",
        annotations(
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        )
    )]
    async fn submit(
        &self,
        Parameters(p): Parameters<SubmitParams>,
    ) -> Result<CallToolResult, McpError> {
        self.with_engine("submit", None, move |_, engine| {
            let v = engine.submit(&p.order_token, &p.answer)?;
            if v["status"] == "invalid" {
                anyhow::bail!(
                    "the answer doesn't match the schema: {}. {}",
                    v["errors"]
                        .as_array()
                        .map(|e| e
                            .iter()
                            .filter_map(Value::as_str)
                            .collect::<Vec<_>>()
                            .join("; "))
                        .unwrap_or_default(),
                    v["rule"].as_str().unwrap_or_default()
                );
            }
            if v["status"] == "refused" {
                anyhow::bail!(
                    "the answer isn't taken: {}. {}",
                    v["why"].as_str().unwrap_or_default(),
                    v["rule"].as_str().unwrap_or_default()
                );
            }
            Ok(v)
        })
        .await
    }

    #[tool(
        name = "ask",
        description = "For a worker: stop and put a question to the person instead of answering. The item comes back to a worker with their answer.",
        annotations(
            destructive_hint = false,
            idempotent_hint = false,
            open_world_hint = false
        )
    )]
    async fn ask(&self, Parameters(p): Parameters<AskParams>) -> Result<CallToolResult, McpError> {
        self.with_engine("ask", None, move |_, engine| {
            engine.ask(&p.order_token, &p.question)
        })
        .await
    }

    #[tool(
        name = "heartbeat",
        description = "For a worker: say you're still at work on a long step. Any call with your token does this; an order that hears nothing for two hours goes to someone else.",
        annotations(
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        )
    )]
    async fn heartbeat(
        &self,
        Parameters(p): Parameters<TokenParams>,
    ) -> Result<CallToolResult, McpError> {
        self.with_engine("heartbeat", None, move |_, engine| {
            engine.heartbeat(&p.order_token)
        })
        .await
    }

    #[tool(
        name = "release",
        description = "Give an order back once its worker has finished without submitting or asking, or never started. While the worker may still be at work, EO Mini waits until it has been quiet for 3 minutes.",
        annotations(
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        )
    )]
    async fn release(
        &self,
        Parameters(p): Parameters<ReleaseParams>,
    ) -> Result<CallToolResult, McpError> {
        self.with_engine("release", None, move |_, engine| {
            engine.release(&p.order_token, p.reason.as_deref())
        })
        .await
    }

    #[tool(
        name = "decide",
        description = "Record the person's answer to a decision that next gave you, with their own words quoted. Never answer for them.",
        annotations(
            destructive_hint = false,
            idempotent_hint = false,
            open_world_hint = false
        )
    )]
    async fn decide(
        &self,
        Parameters(p): Parameters<DecideParams>,
    ) -> Result<CallToolResult, McpError> {
        self.with_engine("decide", None, move |me, engine| {
            if p.quote.trim().is_empty() {
                anyhow::bail!("decide needs the person's own words in quote");
            }
            let future = p.allow_for_future_items == Some(true);
            if future && p.result != "allow_finding" {
                anyhow::bail!("allow_for_future_items goes with the allow_finding result");
            }
            let driver = me.driver_id(engine).ok();
            let d = engine.decide_as(
                &p.decision_id,
                &p.result,
                p.answer.as_deref(),
                "mcp",
                Some(p.quote.trim()),
                driver.as_deref(),
            )?;
            let mut v = serde_json::to_value(d)?;
            if future {
                let (file, added) =
                    engine.allow_for_future_items(&p.decision_id, Some(p.quote.trim()))?;
                v["allowed_findings_file"] = json!(file);
                v["allowed_findings_added"] = json!(added);
                v["note"] = json!("Tell the person to commit eom/allowed-findings.yaml on the base branch, so later items skip the finding.");
            }
            v["rule"] = json!("Call next.");
            Ok(v)
        })
        .await
    }

    #[tool(
        name = "agent_decide",
        description = "Only for a failed job that next gave you with agent_may_decide: record your own judgment, retry, rework or ask_person, with your reason. Ask the person whenever you aren't sure. Never for any other decision or result.",
        annotations(
            destructive_hint = false,
            idempotent_hint = false,
            open_world_hint = false
        )
    )]
    async fn agent_decide(
        &self,
        Parameters(p): Parameters<AgentDecideParams>,
    ) -> Result<CallToolResult, McpError> {
        self.with_engine("agent_decide", None, move |me, engine| {
            let driver = match me.watcher.lock().expect("watcher lock").clone() {
                Some(w) => Some(w),
                None => me.driver_id(engine).ok(),
            };
            engine.agent_decide(&p.decision_id, &p.result, &p.reason, driver.as_deref())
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
        *self.client.lock().expect("client lock") = Some(request.client_info.name.clone());
        self.start_host_run(hosts::Hello {
            client: Some(request.client_info.name.clone()),
            client_version: Some(request.client_info.version.clone()),
            protocol: Some(request.protocol_version.to_string()),
        });
        context.peer.set_peer_info(request.clone());
        self.negotiate_initialize(&request)
    }
}

/// Serves MCP on stdin and stdout until the client goes away.
pub fn serve(cwd: PathBuf, eom_bin: PathBuf, project: Option<String>) -> Result<()> {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    rt.block_on(async move {
        let server = Server::new(cwd, eom_bin, project.as_deref());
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
