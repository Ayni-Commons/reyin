//! `reyin automation pause | resume | status`: the kill switch of the daemon's automation.
//!
//! Everything here goes through the daemon's control socket (`control.rs`); nothing opens a
//! store. `pause` needs no confirmation: stopping is always allowed. `resume` is meant for a
//! person: it asks for a typed confirmation on a terminal, takes no `--yes` and sends the
//! daemon's `confirm` member only after the answer. The `confirm` member
//! is asserted by this client: the terminal check stops pipes, cron jobs, flags, environment
//! variables, flows and webhooks, not a program that allocates a pseudo-terminal or calls the
//! control API directly as the same user (the same limit as `batch run`).

use std::process::ExitCode;

use clap::ArgMatches;

use crate::Global;

/// `reyin automation ...`.
pub(crate) async fn run(global: &Global, sub: &ArgMatches) -> Result<ExitCode, reyin::Error> {
    #[cfg(unix)]
    {
        imp::run(global, sub, &mut crate::origin::RealTerminal).await
    }
    #[cfg(not(unix))]
    {
        let _ = (global, sub);
        Err(super::control::socket_unsupported())
    }
}

#[cfg(unix)]
mod imp {
    use std::process::ExitCode;

    use clap::ArgMatches;
    use serde_json::json;

    use crate::Global;
    use crate::commands::control::{self, Need, confirmed, emit, key_of};
    use crate::origin::{Decision, Terminal, confirm_fresh};
    use crate::output;
    use crate::parse::usage;

    /// What the person types to resume.
    const RESUME_WORD: &str = "RESUME";

    pub(super) async fn run(
        global: &Global,
        sub: &ArgMatches,
        terminal: &mut dyn Terminal,
    ) -> Result<ExitCode, reyin::Error> {
        match sub.subcommand() {
            Some(("pause", args)) => pause(global, args).await,
            Some(("resume", args)) => resume(global, args, terminal).await,
            Some(("status", _)) => status(global).await,
            _ => Ok(output::usage(global.json, "automation needs an action")),
        }
    }

    async fn pause(global: &Global, args: &ArgMatches) -> Result<ExitCode, reyin::Error> {
        let key = key_of(args)?;
        let mut client = control::open(global, Need::Flow).await?;
        let result = client
            .mutate("automation.pause", json!({"idempotency_key": key}), &key)
            .await?;
        emit(global, result, |_| {
            println!(
                "paused: flows and webhook deliveries do not print until `reyin automation resume`"
            );
        });
        Ok(ExitCode::SUCCESS)
    }

    async fn resume(
        global: &Global,
        args: &ArgMatches,
        terminal: &mut dyn Terminal,
    ) -> Result<ExitCode, reyin::Error> {
        let key = key_of(args)?;
        // Without a terminal nothing is asked and the daemon is not contacted: a pipe, a
        // cron job or a flow does not resume, and there is no flag that says it may.
        if !terminal.is_interactive() {
            return Ok(output::usage(
                global.json,
                "automation resume needs a person at a terminal (standard input and output); it has no --yes. Nothing was changed",
            ));
        }
        // Fail early, before asking, when the daemon cannot do it. The connection is not
        // kept: a person may take longer to type than the daemon keeps an idle connection.
        drop(control::open(global, Need::Flow).await?);
        let prompt = format!(
            "Resume printing from flows and webhook deliveries?\nType {RESUME_WORD} to continue: "
        );
        match confirm_fresh(terminal, false, &prompt, RESUME_WORD) {
            Decision::LocalUser(proof) => {
                let mut client = control::open(global, Need::Flow).await?;
                let params = confirmed(json!({"idempotency_key": key}), proof);
                let result = client.mutate("automation.resume", params, &key).await?;
                emit(global, result, |_| println!("resumed"));
                Ok(ExitCode::SUCCESS)
            }
            Decision::Declined => Ok(output::usage(
                global.json,
                "not confirmed; the automation stays paused",
            )),
            Decision::UnattendedYes | Decision::UnattendedNoTerminal => Ok(output::usage(
                global.json,
                "automation resume needs a person at a terminal; nothing was changed",
            )),
        }
    }

    async fn status(global: &Global) -> Result<ExitCode, reyin::Error> {
        let mut client = control::open(global, Need::Flow).await?;
        let status = client.call("status", json!({})).await?;
        let Some(automation) = status.get("automation").cloned() else {
            return Err(usage(
                "the daemon reports no automation module (automation is not enabled)",
            ));
        };
        emit(global, automation, |a| {
            let number = |key: &str| a[key].as_u64().unwrap_or(0);
            let flag = |key: &str| a[key].as_bool().unwrap_or(false);
            println!("paused\t{}", if flag("paused") { "yes" } else { "no" });
            println!("quarantined\t{}", number("quarantined"));
            println!("connections\t{}", number("connections"));
            println!(
                "listening\t{}",
                if flag("listening") { "yes" } else { "no" }
            );
            println!("pollers\t{}", number("pollers"));
            println!("schedules\t{}", number("schedules"));
            println!("queued-runs\t{}", number("queued_runs"));
            println!("local-notices\t{}", number("local_notices"));
        });
        Ok(ExitCode::SUCCESS)
    }
}
