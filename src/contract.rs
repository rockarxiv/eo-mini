//! The contract version: what the plugin, the skills and the binary agree on.
//!
//! The plugin's shim passes the range of contracts it supports in
//! `EOM_CONTRACT_RANGE` (or `--contract-range`). The binary refuses to start
//! outside that range, so the check holds however `eom` is called (plan §3, §7).

use std::fmt;

/// The contract this binary speaks. Every MCP answer carries it.
pub const CONTRACT: u32 = 1;

/// The environment variable a caller uses to pass the contracts it supports.
pub const CONTRACT_ENV: &str = "EOM_CONTRACT_RANGE";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ContractRange {
    pub min: u32,
    pub max: u32,
}

impl ContractRange {
    /// Parses `1`, `1-2` or `1..2` (both ends included).
    pub fn parse(s: &str) -> Result<ContractRange, String> {
        let s = s.trim();
        let bad =
            || format!("`{s}` isn't a contract range; use a number like 1, or a range like 1-2");
        let (a, b) = if let Some((a, b)) = s.split_once("..") {
            (a, b.trim_start_matches('='))
        } else if let Some((a, b)) = s.split_once('-') {
            (a, b)
        } else {
            (s, s)
        };
        let min: u32 = a.trim().parse().map_err(|_| bad())?;
        let max: u32 = b.trim().parse().map_err(|_| bad())?;
        if min > max {
            return Err(bad());
        }
        Ok(ContractRange { min, max })
    }

    pub fn contains(&self, c: u32) -> bool {
        self.min <= c && c <= self.max
    }
}

impl fmt::Display for ContractRange {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.min == self.max {
            write!(f, "{}", self.min)
        } else {
            write!(f, "{} to {}", self.min, self.max)
        }
    }
}

/// Checks the caller's range, if it gave one. The error is the message to print.
pub fn check(range: Option<&str>) -> Result<(), String> {
    let Some(raw) = range.filter(|r| !r.trim().is_empty()) else {
        return Ok(());
    };
    let range = ContractRange::parse(raw)?;
    if range.contains(CONTRACT) {
        return Ok(());
    }
    let fix = if CONTRACT < range.min {
        "Update eom (eom self-update, or install a newer release), then restart the agent session."
    } else {
        "Update the EO Mini plugin or agent files, then restart the agent session."
    };
    Err(format!(
        "This eom speaks contract {CONTRACT}, but its caller supports contract {range}. {fix}"
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_ranges() {
        assert_eq!(
            ContractRange::parse("1").unwrap(),
            ContractRange { min: 1, max: 1 }
        );
        assert_eq!(
            ContractRange::parse("1-3").unwrap(),
            ContractRange { min: 1, max: 3 }
        );
        assert_eq!(
            ContractRange::parse("2..4").unwrap(),
            ContractRange { min: 2, max: 4 }
        );
        assert!(ContractRange::parse("3-1").is_err());
        assert!(ContractRange::parse("x").is_err());
    }

    #[test]
    fn accepts_own_contract_and_refuses_others() {
        assert!(check(None).is_ok());
        assert!(check(Some(&CONTRACT.to_string())).is_ok());
        assert!(check(Some(&format!("{}-{}", CONTRACT + 1, CONTRACT + 2))).is_err());
        if CONTRACT > 0 {
            assert!(check(Some(&format!("0-{}", CONTRACT - 1))).is_err());
        }
    }
}
