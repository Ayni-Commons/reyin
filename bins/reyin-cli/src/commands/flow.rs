// SPDX-FileCopyrightText: 2026 Fernando Sanjar Mazzilli
// SPDX-License-Identifier: MIT OR Apache-2.0

//! `reyin flow ...`: the whole lifecycle of a flow over the daemon's control socket.
//!
//! Everything here goes through the control client (`control.rs`); no command opens a store.
//! Files are read locally with a hard bound (`flowfile.rs`) and sent inline, so the daemon
//! needs no access to the caller's files.
//!
//! `import` and `put` only **hold** a flow (`imported_inactive`): nothing is stored and nothing
//! runs until `approve`, and `enable` refuses a revision that was never approved.
//!
//! Four commands are decided by who asks, and none has a `--yes`:
//!
//! * `approve` shows the capability summary of the held revision *with the bindings applied*
//!   (what the daemon will store, renamed connections included), the copies, the notify texts
//!   and the steps in order (the hash covers the whole bound document), asks for the flow id to
//!   be typed on a terminal, and only then sends `flow.approve_import` with the hash of exactly
//!   the summary that was shown. A summary that changed in between is refused by the daemon
//!   and nothing is approved. The one function that sends the approval takes the proof of the
//!   typed confirmation by value (`origin::TypedConfirmation`).
//! * `confirm-run` lets a run over a print cap continue; `resolve` decides an interrupted
//!   run. Both need the typed run id.
//! * The daemon's own `confirm` member of `flow.approve_import`, `flow.confirm_run` and
//!   `flow.resolve_run` is written only through `control::confirmed`, which needs the proof.
//! * `delete` wants the typed flow id, or `--yes` for a script: deleting data is not a
//!   question of who started it.
//!
//! The typed confirmation is asserted by this client: the terminal check stops pipes, cron
//! jobs, flags, environment variables, flows and webhooks, not a program that allocates a
//! pseudo-terminal or calls the control API directly as the same user (the same limit as
//! `batch run`). A flow, a webhook or the control API never counts as a local user (BAT-78):
//! nothing here changes that.
//!
//! Nothing prints a secret, a payload or a row value: `history` keeps only the fields it
//! knows and shows an excerpt only when the daemon returns one.

use std::process::ExitCode;

use clap::ArgMatches;

use crate::Global;

/// `reyin flow ...`.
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
    use std::io::IsTerminal as _;
    use std::path::Path;
    use std::process::ExitCode;

    use clap::ArgMatches;
    use serde_json::{Map, Value, json};

    use crate::Global;
    use crate::commands::control::{
        self, Client, Need, check_connection_name, confirmed, emit, key_of,
    };
    use crate::commands::flowfile::{self, MAX_FLOW_BYTES, MAX_PAYLOAD_BYTES};
    use crate::origin::{Decision, Terminal, TypedConfirmation, confirm_fresh};
    use crate::output;
    use crate::parse::usage;
    use crate::safe;

    /// The most rows the CLI asks for in one page (the specification's cap).
    const MAX_PAGE: u32 = 100;

    /// The most `--bind` flags one command takes.
    const MAX_BINDINGS: usize = 100;

    /// The longest string of a review line. The summary hash covers the whole summary, so a
    /// review field is never cut short of what the file holds: the bound is far above the
    /// flow file limit (32 KiB), so it never applies to a real flow.
    const REVIEW_CHARS: usize = 1 << 20;

    /// The longest excerpt of a history row that is shown.
    const EXCERPT_CHARS: usize = 240;

    /// The fields of one history row. Nothing else is kept from a reply.
    const HISTORY_FIELDS: [&str; 7] = [
        "run_id",
        "state",
        "trigger_kind",
        "started_at",
        "ended_at",
        "error_code",
        "excerpt",
    ];

    pub(super) async fn run(
        global: &Global,
        sub: &ArgMatches,
        terminal: &mut dyn Terminal,
    ) -> Result<ExitCode, reyin::Error> {
        match sub.subcommand() {
            Some(("list", args)) => list(global, args).await,
            Some(("get", args)) => get(global, args).await,
            Some(("validate", args)) => validate(global, args).await,
            Some(("put", args)) => put(global, args).await,
            Some(("import", args)) => import(global, args).await,
            Some(("approve", args)) => approve(global, args, terminal).await,
            Some(("enable", args)) => set_enabled(global, args, true).await,
            Some(("disable", args)) => set_enabled(global, args, false).await,
            Some(("export", args)) => export(global, args).await,
            Some(("delete", args)) => delete(global, args, terminal).await,
            Some(("run", args)) => start_run(global, args).await,
            Some(("status", args)) => status(global, args).await,
            Some(("confirm-run", args)) => confirm_run(global, args, terminal).await,
            Some(("cancel", args)) => cancel(global, args).await,
            Some(("resolve", args)) => resolve(global, args, terminal).await,
            Some(("history", args)) => history(global, args).await,
            _ => Ok(output::usage(global.json, "flow needs an action")),
        }
    }

    // ---- arguments ----------------------------------------------------------------------

    /// `[a-z0-9][a-z0-9-]{0,max-1}`: the grammar of flow ids, run ids and aliases.
    fn is_slug(text: &str, max: usize) -> bool {
        let bytes = text.as_bytes();
        !bytes.is_empty()
            && bytes.len() <= max
            && (bytes[0].is_ascii_lowercase() || bytes[0].is_ascii_digit())
            && bytes
                .iter()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'-')
    }

    /// Whether a person can both read a review on standard error and answer on a terminal.
    fn at_terminal(terminal: &dyn Terminal) -> bool {
        terminal.is_interactive() && terminal.review_visible()
    }

    fn flow_id_arg(args: &ArgMatches) -> Result<String, reyin::Error> {
        let id = args
            .get_one::<String>("flow")
            .ok_or_else(|| usage("a flow id is required"))?;
        if is_slug(id, 64) {
            Ok(id.clone())
        } else {
            Err(usage(
                "a flow id is 1 to 64 characters of a-z, 0-9 and - and starts with a letter or digit",
            ))
        }
    }

    fn run_id_arg(args: &ArgMatches) -> Result<String, reyin::Error> {
        let id = args
            .get_one::<String>("run")
            .ok_or_else(|| usage("a run id is required"))?;
        if is_slug(id, 64) {
            Ok(id.clone())
        } else {
            Err(usage(
                "a run id is 1 to 64 characters of a-z, 0-9 and - and starts with a letter or digit",
            ))
        }
    }

    fn page_args(args: &ArgMatches, params: &mut Map<String, Value>) -> Result<(), reyin::Error> {
        if let Some(limit) = args.get_one::<u32>("limit") {
            if !(1..=MAX_PAGE).contains(limit) {
                return Err(usage("--limit is 1 to 100"));
            }
            params.insert("limit".into(), json!(limit));
        }
        if let Some(cursor) = args.get_one::<String>("cursor") {
            if cursor.is_empty() || cursor.len() > 16 || !cursor.bytes().all(|b| b.is_ascii_digit())
            {
                return Err(usage("--cursor is the number a previous page returned"));
            }
            params.insert("cursor".into(), json!(cursor));
        }
        Ok(())
    }

    /// The `bindings` object of the daemon from the `--bind KIND:ALIAS=NAME` flags. All three
    /// groups are always present, so a flow that needs none is sent `{}` members.
    fn bindings_of(args: &ArgMatches) -> Result<Value, reyin::Error> {
        let mut groups: [(&str, Map<String, Value>); 3] = [
            ("connections", Map::new()),
            ("printers", Map::new()),
            ("templates", Map::new()),
        ];
        let flags: Vec<&String> = args
            .get_many::<String>("bind")
            .map(Iterator::collect)
            .unwrap_or_default();
        if flags.len() > MAX_BINDINGS {
            return Err(usage("at most 100 --bind flags"));
        }
        for flag in flags {
            let bad = || {
                usage(format!(
                    "--bind is connection:ALIAS=NAME, printer:ALIAS=ID or template:ALIAS=ID, not {:?}",
                    safe::clean(flag, 60)
                ))
            };
            let (kind, rest) = flag.split_once(':').ok_or_else(bad)?;
            let (alias, name) = rest.split_once('=').ok_or_else(bad)?;
            let index = match kind {
                "connection" => 0,
                "printer" => 1,
                "template" => 2,
                _ => return Err(bad()),
            };
            if !is_slug(alias, 40) || alias == "local" {
                return Err(usage(format!(
                    "the alias {:?} is 1 to 40 characters of a-z, 0-9 and -, and is not \"local\"",
                    safe::clean(alias, 60)
                )));
            }
            let name_ok = if index == 0 {
                check_connection_name(name).is_ok()
            } else {
                (1..=64).contains(&name.len())
                    && name.bytes().all(|b| {
                        b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b':' | b'-')
                    })
            };
            if !name_ok {
                return Err(usage(format!(
                    "the bound name for {:?} is not valid (1 to 64 characters of letters, digits and . _ : -; a connection name is a-z, 0-9 and -)",
                    safe::clean(alias, 60)
                )));
            }
            if groups[index]
                .1
                .insert(alias.to_owned(), json!(name))
                .is_some()
            {
                return Err(usage(format!(
                    "{kind} alias {:?} is bound twice",
                    safe::clean(alias, 60)
                )));
            }
        }
        let mut object = Map::new();
        for (group, map) in groups {
            object.insert(group.to_owned(), Value::Object(map));
        }
        Ok(Value::Object(object))
    }

    fn file_arg<'a>(args: &'a ArgMatches, name: &str) -> Result<&'a Path, reyin::Error> {
        args.get_one::<std::path::PathBuf>(name)
            .map(std::path::PathBuf::as_path)
            .ok_or_else(|| usage("a file is required"))
    }

    // ---- showing ------------------------------------------------------------------------

    fn s(value: &Value) -> String {
        safe::clean(value.as_str().unwrap_or("?"), REVIEW_CHARS)
    }

    fn yes_no(value: &Value) -> &'static str {
        if value.as_bool().unwrap_or(false) {
            "yes"
        } else {
            "no"
        }
    }

    fn list_of(value: &Value) -> String {
        let items: Vec<String> = value.as_array().into_iter().flatten().map(s).collect();
        if items.is_empty() {
            "-".to_owned()
        } else {
            items.join(", ")
        }
    }

    /// The capability summary as lines: everything the hash covers, so a person who reads
    /// them has seen what they approve.
    fn summary_lines(summary: &Value) -> Vec<String> {
        let mut lines = Vec::new();
        let t = &summary["trigger"];
        let mut trigger = format!("trigger\t{}", s(&t["kind"]));
        if let Some(c) = t["connection"].as_str() {
            trigger.push_str(&format!("\tconnection\t{}", safe::clean(c, REVIEW_CHARS)));
        }
        if let Some(c) = t["topic"].as_str() {
            trigger.push_str(&format!("\ttopic\t{}", safe::clean(c, REVIEW_CHARS)));
        }
        if let Some(n) = t["every_secs"].as_u64() {
            trigger.push_str(&format!("\tevery-secs\t{n}"));
        }
        if let Some(n) = t["reconcile_secs"].as_u64() {
            trigger.push_str(&format!("\treconcile-secs\t{n}"));
        }
        lines.push(trigger);
        lines.push(format!("printers\t{}", list_of(&summary["printers"])));
        lines.push(format!("templates\t{}", list_of(&summary["templates"])));
        for d in summary["destinations"].as_array().into_iter().flatten() {
            lines.push(format!(
                "destination\t{}\tkind\t{}\trequests\t{}",
                s(&d["alias"]),
                d["kind"]
                    .as_str()
                    .map_or_else(|| "-".to_owned(), |k| safe::clean(k, REVIEW_CHARS)),
                list_of(&d["requests"])
            ));
        }
        for f in summary["outbound_fields"].as_array().into_iter().flatten() {
            lines.push(format!(
                "leaves-the-machine\t{}\t{}",
                s(&f["destination"]),
                s(&f["path"])
            ));
        }
        let kinds: Vec<String> = summary["step_kinds"]
            .as_object()
            .into_iter()
            .flatten()
            .map(|(k, n)| format!("{}={}", safe::clean(k, 60), n.as_u64().unwrap_or(0)))
            .collect();
        lines.push(format!(
            "steps\t{}",
            if kinds.is_empty() {
                "-".to_owned()
            } else {
                kinds.join(", ")
            }
        ));
        lines.push(format!("prints\t{}", yes_no(&summary["prints"])));
        for p in summary["print_steps"].as_array().into_iter().flatten() {
            lines.push(format!(
                "print-step\t{}\t{}\tcopies\t{}",
                s(&p["step"]),
                s(&p["kind"]),
                p["copies"].as_u64().unwrap_or(0)
            ));
        }
        if summary["print_steps"]
            .as_array()
            .is_some_and(|p| p.len() > 1 || p.iter().any(|x| x["copies"].as_u64() > Some(1)))
        {
            lines.push(format!(
                "copies-total\t{}",
                summary["copies_total"].as_u64().unwrap_or(0)
            ));
        }
        if let Some(n) = summary["max_prints_per_run"].as_u64() {
            lines.push(format!("max-prints-per-run\t{n}"));
        }
        for n in summary["notifications"].as_array().into_iter().flatten() {
            lines.push(format!(
                "notify\t{}\t{}\t{}",
                s(&n["step"]),
                s(&n["connection"]),
                s(&n["message"])
            ));
        }
        for r in summary["renamed_connections"]
            .as_array()
            .into_iter()
            .flatten()
        {
            lines.push(format!(
                "renamed-connection\t{}\tbecomes\t{}",
                s(&r["alias"]),
                s(&r["host"])
            ));
        }
        for n in summary["notices"].as_array().into_iter().flatten() {
            lines.push(format!("notice\t{}", s(n)));
        }
        if let Some(h) = summary["hash"].as_str() {
            lines.push(format!("summary-hash\t{}", safe::clean(h, 80)));
        }
        lines
    }

    /// Run status as lines (state, steps, batches): identifiers and states only.
    fn status_lines(r: &Value) -> Vec<String> {
        if r["changed"].as_bool() == Some(false) {
            return vec![format!(
                "unchanged\tseq\t{}",
                r["seq"].as_i64().unwrap_or(0)
            )];
        }
        let mut lines = vec![
            format!("state\t{}", s(&r["state"])),
            format!("seq\t{}", r["seq"].as_i64().unwrap_or(0)),
        ];
        for step in r["steps"].as_array().into_iter().flatten() {
            let mut line = format!(
                "step\t{}\t{}\tattempts\t{}",
                s(&step["step"]),
                s(&step["state"]),
                step["attempts"].as_u64().unwrap_or(0)
            );
            if let Some(code) = step["error_code"].as_str() {
                line.push_str(&format!("\terror\t{}", safe::clean(code, 60)));
            }
            lines.push(line);
        }
        if let Some(code) = r["failure"]["code"].as_str() {
            lines.push(format!(
                "failure\t{}\t{}",
                safe::clean(code, 60),
                s(&r["failure"]["message"])
            ));
        }
        for b in r["batches"].as_array().into_iter().flatten() {
            lines.push(format!("batch\t{}\t{}", s(&b["batch_id"]), s(&b["state"])));
        }
        lines
    }

    /// Like `safe::clean_value` but without the cut: a flow document is shown whole, with
    /// controls and invisible format characters written out.
    fn clean_whole(value: &mut Value) {
        const WHOLE: usize = 1 << 20;
        match value {
            Value::String(text) => *text = safe::clean(text, WHOLE),
            Value::Array(items) => items.iter_mut().for_each(clean_whole),
            Value::Object(map) => {
                let old = std::mem::take(map);
                for (key, mut item) in old {
                    clean_whole(&mut item);
                    map.insert(safe::clean(&key, WHOLE), item);
                }
            }
            _ => {}
        }
    }

    /// [`emit`] for a document that is shown whole (a flow).
    fn emit_whole(global: &Global, mut value: Value, human: impl FnOnce(&Value)) {
        clean_whole(&mut value);
        if global.json {
            output::json_document(&value);
        } else {
            human(&value);
        }
    }

    // ---- reading ------------------------------------------------------------------------

    /// Which revision runs while another is held: the stored one, as the daemon says.
    fn running_lines(reply: &Value) -> Vec<String> {
        match reply["running_revision"].as_u64() {
            Some(n) if reply["running_enabled"].as_bool() == Some(true) => vec![format!(
                "running\trevision\t{n}\t(the approved revision keeps running until you approve this one; approving it stores it disabled, so enable the flow again afterwards)"
            )],
            Some(n) => vec![format!(
                "stored\trevision\t{n}\t(disabled; unchanged by this held revision)"
            )],
            None => Vec::new(),
        }
    }

    /// The tail of a list row: a held-only flow awaits approval; a stored flow that was never
    /// approved cannot be enabled; a stored flow with a newer held revision says so.
    fn list_note(row: &Value) -> &'static str {
        if row["state"].as_str() == Some("imported_inactive") {
            "\theld, awaiting approval"
        } else if row["approved"].as_bool() == Some(false) {
            if row["held"].as_bool() == Some(true) {
                "\tapproval-required\theld"
            } else {
                "\tapproval-required"
            }
        } else if row["held"].as_bool() == Some(true) {
            "\theld"
        } else {
            ""
        }
    }

    async fn list(global: &Global, args: &ArgMatches) -> Result<ExitCode, reyin::Error> {
        let mut params = Map::new();
        page_args(args, &mut params)?;
        let mut client = control::open(global, Need::Flow).await?;
        let result = client.call("flow.list", Value::Object(params)).await?;
        emit(global, result, |r| {
            for f in r["flows"].as_array().into_iter().flatten() {
                let trigger = f["triggers"]
                    .as_array()
                    .and_then(|t| t.first())
                    .map_or_else(|| "-".to_owned(), |t| s(&t["kind"]));
                outln!(
                    "{}\trevision\t{}\tenabled\t{}\ttrigger\t{}\tupdated\t{}{}",
                    s(&f["flow_id"]),
                    f["revision"].as_u64().unwrap_or(0),
                    yes_no(&f["enabled"]),
                    trigger,
                    f["updated_at"].as_u64().unwrap_or(0),
                    list_note(f)
                );
            }
            if let Some(next) = r["next_cursor"].as_str() {
                outln!("next-cursor\t{next}");
            }
        });
        Ok(ExitCode::SUCCESS)
    }

    async fn get(global: &Global, args: &ArgMatches) -> Result<ExitCode, reyin::Error> {
        let id = flow_id_arg(args)?;
        let mut params = Map::new();
        params.insert("flow_id".into(), json!(id));
        if args.get_many::<String>("bind").is_some() {
            params.insert("bindings".into(), bindings_of(args)?);
        }
        let mut client = control::open(global, Need::Flow).await?;
        let result = client.call("flow.get", Value::Object(params)).await?;
        emit_whole(global, result, |r| {
            outln!("flow\t{}", safe::clean(&id, 64));
            outln!("state\t{}", s(&r["state"]));
            outln!("revision\t{}", r["revision"].as_u64().unwrap_or(0));
            outln!("enabled\t{}", yes_no(&r["enabled"]));
            outln!("approved\t{}", yes_no(&r["approved"]));
            if let Some(h) = r["approval_hash"].as_str() {
                outln!("approval-hash\t{}", safe::clean(h, 80));
            }
            for line in summary_lines(&r["summary"]) {
                outln!("{line}");
            }
            if let Some(held) = r["held"].as_object() {
                outln!(
                    "held\trevision\t{}\tawaiting approval: reyin flow approve {id} --bind ...",
                    held.get("revision").and_then(Value::as_u64).unwrap_or(0)
                );
                // What approval would store: with `--bind` the daemon shows the summary with
                // the bindings applied; without, the file's own.
                if let Some(summary) = held.get("summary") {
                    for line in summary_lines(summary) {
                        outln!("held\t{line}");
                    }
                }
            }
            outln!("(the whole document: reyin flow export {id}, or --json)");
        });
        Ok(ExitCode::SUCCESS)
    }

    async fn validate(global: &Global, args: &ArgMatches) -> Result<ExitCode, reyin::Error> {
        // Read first: a file over the bound never causes a connection.
        let text = flowfile::read_text(file_arg(args, "file")?, "flow file", MAX_FLOW_BYTES)?;
        let mut client = control::open(global, Need::Flow).await?;
        let result = client
            .call("flow.validate", json!({"flow": {"inline": text}}))
            .await?;
        let valid = result["valid"].as_bool().unwrap_or(false);
        emit(global, result, |r| {
            outln!("valid\t{}", yes_no(&r["valid"]));
            if r["valid"].as_bool() == Some(true) {
                outln!("bound\t{}", yes_no(&r["bound"]));
                outln!("runnable\t{}", yes_no(&r["runnable"]));
            }
            for c in r["required_connections"].as_array().into_iter().flatten() {
                outln!("requires-connection\t{}\t{}", s(&c["alias"]), s(&c["kind"]));
            }
            for i in r["issues"].as_array().into_iter().flatten() {
                outln!(
                    "issue\t{}\t{}\t{}\t{}",
                    s(&i["severity"]),
                    s(&i["path"]),
                    s(&i["code"]),
                    s(&i["message"])
                );
            }
        });
        // A flow that does not validate is a nonzero exit, so a script can gate on it.
        Ok(if valid {
            ExitCode::SUCCESS
        } else {
            ExitCode::from(1)
        })
    }

    // ---- changing -----------------------------------------------------------------------

    async fn put(global: &Global, args: &ArgMatches) -> Result<ExitCode, reyin::Error> {
        let text = flowfile::read_text(file_arg(args, "file")?, "flow file", MAX_FLOW_BYTES)?;
        let mut params = Map::new();
        params.insert("flow".into(), json!({"inline": text}));
        if let Some(revision) = args.get_one::<u32>("expected-revision") {
            params.insert("expected_revision".into(), json!(revision));
        }
        let key = key_of(args)?;
        params.insert("idempotency_key".into(), json!(key));
        let mut client = control::open(global, Need::Flow).await?;
        let result = client
            .mutate("flow.put", Value::Object(params), &key)
            .await?;
        emit(global, result, |r| {
            let id = s(&r["flow_id"]);
            let revision = r["revision"].as_u64().unwrap_or(0);
            if r["state"].as_str() == Some("imported_inactive") {
                outln!("held\t{id}\trevision\t{revision}\timported_inactive");
                outln!(
                    "this content is held: it is not active and nothing runs from it; the revision that runs, if any, is unchanged"
                );
                outln!(
                    "review it with `reyin flow get {id} --bind ...` and approve it with `reyin flow approve {id} --bind ...`"
                );
                for line in running_lines(r) {
                    outln!("{line}");
                }
                for line in summary_lines(&r["report"]["summary"]) {
                    outln!("{line}");
                }
                for i in r["report"]["issues"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .take(20)
                {
                    outln!(
                        "issue\t{}\t{}\t{}",
                        s(&i["path"]),
                        s(&i["code"]),
                        s(&i["message"])
                    );
                }
            } else {
                outln!("stored\t{id}\trevision\t{revision}\t{}", s(&r["state"]));
                if r["reenable_failed"].as_bool() == Some(true) {
                    outln!(
                        "the flow stayed disabled: enable it again with `reyin flow enable {id}`"
                    );
                }
            }
        });
        Ok(ExitCode::SUCCESS)
    }

    async fn import(global: &Global, args: &ArgMatches) -> Result<ExitCode, reyin::Error> {
        let text = flowfile::read_text(file_arg(args, "file")?, "flow file", MAX_FLOW_BYTES)?;
        let bindings = bindings_of(args)?;
        let key = key_of(args)?;
        let mut client = control::open(global, Need::Flow).await?;
        let params =
            json!({"flow": {"inline": text}, "bindings": bindings, "idempotency_key": key});
        let result = client.mutate("flow.import", params, &key).await?;
        emit(global, result, |r| {
            let id = s(&r["flow_id"]);
            outln!(
                "held\t{id}\trevision\t{}\timported_inactive",
                r["revision"].as_u64().unwrap_or(0)
            );
            outln!(
                "this flow is held: nothing is stored and nothing runs from it; review it with `reyin flow get {id} --bind ...` and approve it with `reyin flow approve {id} --bind ...`"
            );
            for line in running_lines(r) {
                outln!("{line}");
            }
            for line in summary_lines(&r["summary"]) {
                outln!("{line}");
            }
        });
        Ok(ExitCode::SUCCESS)
    }

    async fn set_enabled(
        global: &Global,
        args: &ArgMatches,
        enabled: bool,
    ) -> Result<ExitCode, reyin::Error> {
        let id = flow_id_arg(args)?;
        let key = key_of(args)?;
        let mut client = control::open(global, Need::Flow).await?;
        let params = json!({"flow_id": id, "enabled": enabled, "idempotency_key": key});
        let result = client
            .mutate("flow.set_enabled", params, &key)
            .await
            .map_err(|mut error| {
                // The daemon's refusal says why; this adds the command that fixes it.
                if enabled && error.message.contains("approval_required") {
                    if error.message.contains("never approved") {
                        // Nothing is held: the revision came in before approval was recorded.
                        error.message.push_str(&format!(
                            "; export it with `reyin flow export {id} -o FILE`, raise its revision by one, import it with `reyin flow import FILE --bind ...`, then approve it with `reyin flow approve {id} --bind ...`"
                        ));
                    } else {
                        error.message.push_str(&format!(
                            "; review it with `reyin flow get {id} --bind ...`, then approve it with `reyin flow approve {id} --bind ...`"
                        ));
                    }
                }
                error
            })?;
        emit(global, result, |r| {
            outln!(
                "{}\t{}",
                s(&r["flow_id"]),
                if r["enabled"].as_bool() == Some(true) {
                    "enabled"
                } else {
                    "disabled"
                }
            );
        });
        Ok(ExitCode::SUCCESS)
    }

    async fn export(global: &Global, args: &ArgMatches) -> Result<ExitCode, reyin::Error> {
        let id = flow_id_arg(args)?;
        let out = args.get_one::<std::path::PathBuf>("out");
        let mut client = control::open(global, Need::Flow).await?;
        let result = client.call("flow.export", json!({"flow_id": id})).await?;
        let mut document = result["flow"].clone();
        if document.is_null() {
            return Err(usage("the daemon returned no flow"));
        }
        // The file holds the document as the daemon returned it. A terminal gets it with
        // controls and invisible characters written out.
        if out.is_none() && std::io::stdout().is_terminal() {
            clean_whole(&mut document);
        }
        let mut text = serde_json::to_string_pretty(&document)
            .map_err(|error| crate::parse::internal(format!("cannot encode the flow: {error}")))?;
        text.push('\n');
        match out {
            Some(path) => {
                flowfile::write_new(path, text.as_bytes())?;
                let shown = safe::text(&path.display().to_string());
                if global.json {
                    output::json_document(&json!({"out": shown}));
                } else {
                    outln!("exported\t{id}\t{shown}");
                }
            }
            None if global.json => {
                // As the daemon returned it (JSON escapes controls itself); on a terminal it
                // is cleaned for display like every other document.
                let mut result = result;
                if std::io::stdout().is_terminal() {
                    clean_whole(&mut result);
                }
                output::json_document(&result);
            }
            None => out!("{text}"),
        }
        Ok(ExitCode::SUCCESS)
    }

    async fn start_run(global: &Global, args: &ArgMatches) -> Result<ExitCode, reyin::Error> {
        let id = flow_id_arg(args)?;
        // A run is a dry run unless `--live` says otherwise (fail closed in the CLI; the
        // daemon's own default is live).
        let live = args.get_flag("live");
        let payload = match args.get_one::<std::path::PathBuf>("payload") {
            Some(path) => {
                let text = flowfile::read_text(path, "payload file", MAX_PAYLOAD_BYTES)?;
                let value: Value = serde_json::from_str(&text)
                    .map_err(|_| usage("the payload file is not valid JSON"))?;
                if !value.is_object() {
                    return Err(usage("the payload file must hold a JSON object"));
                }
                Some(value)
            }
            None => None,
        };
        let key = key_of(args)?;
        let mut params = Map::new();
        params.insert("flow_id".into(), json!(id));
        params.insert("mode".into(), json!(if live { "live" } else { "dry" }));
        if let Some(payload) = payload {
            params.insert("trigger".into(), payload);
        }
        params.insert("idempotency_key".into(), json!(key));
        let mut client = control::open(global, Need::Flow).await?;
        let result = client
            .mutate("flow.run", Value::Object(params), &key)
            .await?;
        emit(global, result, |r| {
            outln!("run\t{}", s(&r["run_id"]));
            outln!("mode\t{}", if live { "live" } else { "dry" });
            outln!("state\t{}", s(&r["state"]));
        });
        if !live && !global.json {
            eprintln!("reyin: dry run: nothing is sent to a printer; add --live to print");
        }
        Ok(ExitCode::SUCCESS)
    }

    async fn status(global: &Global, args: &ArgMatches) -> Result<ExitCode, reyin::Error> {
        let run = run_id_arg(args)?;
        let mut params = Map::new();
        params.insert("run_id".into(), json!(run));
        if let Some(seq) = args.get_one::<i64>("since-seq") {
            params.insert("since_seq".into(), json!(seq));
        }
        let mut client = control::open(global, Need::Flow).await?;
        let result = client
            .call("flow.run_status", Value::Object(params))
            .await?;
        emit(global, result, |r| {
            for line in status_lines(r) {
                outln!("{line}");
            }
        });
        Ok(ExitCode::SUCCESS)
    }

    async fn cancel(global: &Global, args: &ArgMatches) -> Result<ExitCode, reyin::Error> {
        let run = run_id_arg(args)?;
        let key = key_of(args)?;
        let mut client = control::open(global, Need::Flow).await?;
        let params = json!({"run_id": run, "idempotency_key": key});
        let result = client.mutate("flow.cancel_run", params, &key).await?;
        emit(global, result, |r| {
            outln!("{}\t{}", s(&r["run_id"]), s(&r["state"]));
            if r["batches_untouched"].as_bool() == Some(true) {
                outln!(
                    "batches the run made are untouched: a pending or running batch still needs `reyin batch` to release or cancel it"
                );
            }
        });
        Ok(ExitCode::SUCCESS)
    }

    async fn history(global: &Global, args: &ArgMatches) -> Result<ExitCode, reyin::Error> {
        let id = flow_id_arg(args)?;
        let mut params = Map::new();
        params.insert("flow_id".into(), json!(id));
        let states: Vec<&String> = args
            .get_many::<String>("state")
            .map(Iterator::collect)
            .unwrap_or_default();
        if states.len() > 8 {
            return Err(usage("at most 8 --state values"));
        }
        for state in &states {
            let ok = !state.is_empty()
                && state.len() <= 32
                && state.bytes().all(|b| b.is_ascii_lowercase() || b == b'_');
            if !ok {
                return Err(usage("--state is a run state such as succeeded or failed"));
            }
        }
        if !states.is_empty() {
            params.insert("states".into(), json!(states));
        }
        page_args(args, &mut params)?;
        let mut client = control::open(global, Need::Flow).await?;
        let result = client.call("flow.history", Value::Object(params)).await?;
        let kept = history_only(&result);
        emit(global, kept, |r| {
            let mut lines = Vec::new();
            for row in r["runs"].as_array().into_iter().flatten() {
                let mut line = format!(
                    "{}\t{}\t{}\tstarted\t{}\tended\t{}",
                    s(&row["run_id"]),
                    s(&row["state"]),
                    s(&row["trigger_kind"]),
                    row["started_at"].as_u64().unwrap_or(0),
                    row["ended_at"].as_u64().unwrap_or(0),
                );
                if let Some(code) = row["error_code"].as_str() {
                    line.push_str(&format!("\terror\t{}", safe::clean(code, 60)));
                }
                if let Some(excerpt) = shown_excerpt(&row["excerpt"]) {
                    line.push_str(&format!("\texcerpt\t{excerpt}"));
                }
                lines.push(line);
            }
            if let Some(next) = r["next_cursor"].as_str() {
                lines.push(format!("next-cursor\t{next}"));
            }
            crate::output::write_lines(&lines);
        });
        Ok(ExitCode::SUCCESS)
    }

    /// The excerpt a row carries, when the daemon returned one that says something.
    fn shown_excerpt(excerpt: &Value) -> Option<String> {
        let empty = excerpt.is_null()
            || excerpt.as_object().is_some_and(Map::is_empty)
            || excerpt.as_array().is_some_and(Vec::is_empty)
            || excerpt.as_str().is_some_and(str::is_empty);
        (!empty).then(|| safe::clean(&excerpt.to_string(), EXCERPT_CHARS))
    }

    /// The history document reduced to the fields this client knows: whatever else a reply
    /// carries is not shown, in either output mode.
    pub(super) fn history_only(result: &Value) -> Value {
        let rows: Vec<Value> = result["runs"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|row| {
                let mut kept = Map::new();
                for key in HISTORY_FIELDS {
                    if let Some(v) = row.get(key).filter(|v| !v.is_null() || key == "excerpt") {
                        kept.insert(key.to_owned(), v.clone());
                    }
                }
                Value::Object(kept)
            })
            .collect();
        let next = result["next_cursor"]
            .as_str()
            .map_or(Value::Null, |c| json!(c));
        json!({"runs": rows, "next_cursor": next})
    }

    // ---- the decisions that need a person ------------------------------------------------

    /// The held revision a `flow.get` reply shows: `(revision, summary, hash)`. The summary
    /// must carry the same hash the reply names, so the hash that is sent is the hash of the
    /// summary that is shown.
    fn held_of(reply: &Value, id: &str) -> Result<(u64, Value, String, Value), reyin::Error> {
        let held = if reply["state"].as_str() == Some("imported_inactive") {
            reply
        } else if reply["held"].is_object() {
            &reply["held"]
        } else {
            return Err(usage(format!(
                "{id} has no held revision to approve (a revision that came in through `flow import` or `flow put` is held until it is approved)"
            )));
        };
        let inconsistent = || usage("the daemon's answer is inconsistent; nothing was approved");
        let revision = held["revision"]
            .as_u64()
            .filter(|r| u32::try_from(*r).is_ok())
            .ok_or_else(inconsistent)?;
        let hash = held["summary_hash"].as_str().ok_or_else(inconsistent)?;
        let summary = held["summary"].clone();
        let in_summary = summary["hash"].as_str().ok_or_else(inconsistent)?;
        let hash_ok = hash.len() == 64 && hash.bytes().all(|b| b.is_ascii_hexdigit());
        if !summary.is_object() || in_summary != hash || !hash_ok {
            return Err(inconsistent());
        }
        Ok((revision, summary, hash.to_owned(), held["flow"].clone()))
    }

    /// The canonical bound document as indented lines, nothing cut (it is at most 32 KiB).
    fn document_lines(flow: &Value) -> Vec<String> {
        let mut shown = flow.clone();
        clean_whole(&mut shown);
        serde_json::to_string_pretty(&shown)
            .unwrap_or_default()
            .lines()
            .map(|l| format!("  {l}"))
            .collect()
    }

    /// The steps of the document that will be stored, in order: id, kind and name. What is
    /// shown is the document the hash covers, not a summary of it.
    fn step_lines(flow: &Value) -> Vec<String> {
        flow["steps"]
            .as_array()
            .into_iter()
            .flatten()
            .enumerate()
            .map(|(i, st)| {
                format!(
                    "step\t{}\t{}\t{}\t{}",
                    i + 1,
                    s(&st["id"]),
                    s(&st["kind"]),
                    st["name"]
                        .as_str()
                        .map_or_else(|| "-".to_owned(), |n| safe::clean(n, REVIEW_CHARS))
                )
            })
            .collect()
    }

    /// Send `flow.approve_import`. The only function that does: it takes the proof that a
    /// person typed the flow id at a terminal, by value, so the call cannot be made without
    /// one (a source-scan test checks that the method is named only here).
    async fn send_approval(
        client: &mut Client,
        proof: TypedConfirmation,
        params: Value,
        key: &str,
    ) -> Result<Value, reyin::Error> {
        // The daemon's `confirm` member, written only by `control::confirmed`.
        let params = confirmed(params, proof);
        client.mutate("flow.approve_import", params, key).await
    }

    /// Send `flow.confirm_run`, with the same rule as [`send_approval`].
    async fn send_confirm_run(
        client: &mut Client,
        proof: TypedConfirmation,
        params: Value,
        key: &str,
    ) -> Result<Value, reyin::Error> {
        let params = confirmed(params, proof);
        client.mutate("flow.confirm_run", params, key).await
    }

    async fn approve(
        global: &Global,
        args: &ArgMatches,
        terminal: &mut dyn Terminal,
    ) -> Result<ExitCode, reyin::Error> {
        let id = flow_id_arg(args)?;
        let bindings = bindings_of(args)?;
        let key = key_of(args)?;
        // Without a terminal nothing is asked and the daemon is not contacted: a pipe, a cron
        // job or a flow does not approve, and there is no flag that says it may.
        if !at_terminal(terminal) {
            return Ok(output::usage(
                global.json,
                "flow approve needs a person at a terminal (standard input, output and error); it has no --yes. Nothing was approved",
            ));
        }
        let mut client = control::open(global, Need::Flow).await?;
        let reply = client
            .call("flow.get", json!({"flow_id": id, "bindings": bindings}))
            .await?;
        let (revision, summary, hash, document) = held_of(&reply, &id)?;
        // The connection is not kept: a person may take longer to read than the daemon
        // keeps an idle connection.
        drop(client);
        // The review goes to standard error, with the prompt, so `--json` keeps standard
        // output for the result.
        eprintln!("Flow {id}, held revision {revision}, as it will be stored with your bindings:");
        for line in summary_lines(&summary) {
            eprintln!("{line}");
        }
        // The steps of the document that will be stored, in order: the approval covers all of
        // it, not only the summary above.
        for line in step_lines(&document) {
            eprintln!("{line}");
        }
        // And the whole document the hash covers (what the summary does not show: `when`
        // conditions, label data, request literals, headers, history, limits, retries), with
        // controls and invisible characters written out.
        eprintln!("document (everything the approval covers):");
        for line in document_lines(&document) {
            eprintln!("{line}");
        }
        let prompt = format!(
            "Approve {id} revision {revision} with exactly this document?\nIt is stored disabled; enabling is a separate step. If {id} is enabled now, it keeps running its approved revision until you approve this one, and then stops until you enable it again.\nType the flow id ({id}) to continue: "
        );
        match confirm_fresh(terminal, false, &prompt, &id) {
            Decision::LocalUser(proof) => {
                let mut client = control::open(global, Need::Flow).await?;
                let params = json!({
                    "flow_id": id,
                    "revision": revision,
                    "bindings": bindings,
                    "summary_hash": hash,
                    "idempotency_key": key,
                });
                let result = send_approval(&mut client, proof, params, &key)
                    .await
                    .map_err(|mut error| {
                        if error.message.contains("summary_changed") {
                            error.message.push_str(&format!(
                                "; nothing was approved: look at the flow again with `reyin flow get {id} --bind ...`"
                            ));
                        }
                        error
                    })?;
                emit(global, result, |r| {
                    outln!(
                        "approved\t{}\trevision\t{}\tstored disabled",
                        s(&r["flow_id"]),
                        r["revision"].as_u64().unwrap_or(0)
                    );
                    for c in r["renamed_connections"].as_array().into_iter().flatten() {
                        outln!(
                            "renamed-connection\t{}\tbecomes\t{}",
                            s(&c["alias"]),
                            s(&c["host"])
                        );
                    }
                    outln!("enable it with `reyin flow enable {id}`");
                });
                Ok(ExitCode::SUCCESS)
            }
            Decision::Declined => Ok(output::usage(
                global.json,
                "not confirmed; nothing was approved",
            )),
            Decision::UnattendedYes | Decision::UnattendedNoTerminal => Ok(output::usage(
                global.json,
                "flow approve needs a person at a terminal; nothing was approved",
            )),
        }
    }

    async fn delete(
        global: &Global,
        args: &ArgMatches,
        terminal: &mut dyn Terminal,
    ) -> Result<ExitCode, reyin::Error> {
        let id = flow_id_arg(args)?;
        let key = key_of(args)?;
        let yes = args.get_flag("yes");
        if !yes && !at_terminal(terminal) {
            return Ok(output::usage(
                global.json,
                "flow delete needs a person at a terminal (standard input, output and error), or --yes; nothing was deleted",
            ));
        }
        if !yes {
            // Fail early, before asking, when the daemon cannot be reached or there is no
            // such flow; the connection is not kept while the person types.
            let mut client = control::open(global, Need::Flow).await?;
            client.call("flow.get", json!({"flow_id": id})).await?;
        }
        let prompt = format!(
            "Delete flow {id}? A held, unapproved revision of it is deleted too. This cannot be undone; its run history is kept until the retention period.\nType the flow id ({id}) to continue: "
        );
        match confirm_fresh(terminal, yes, &prompt, &id) {
            Decision::LocalUser(proof) => drop(proof),
            Decision::UnattendedYes => {}
            Decision::Declined => {
                return Ok(output::usage(
                    global.json,
                    "not confirmed; nothing was deleted",
                ));
            }
            Decision::UnattendedNoTerminal => {
                return Ok(output::usage(
                    global.json,
                    "flow delete needs a person at a terminal, or --yes; nothing was deleted",
                ));
            }
        }
        let mut client = control::open(global, Need::Flow).await?;
        let params = json!({"flow_id": id, "idempotency_key": key});
        let result = client.mutate("flow.delete", params, &key).await?;
        emit(global, result, |r| outln!("deleted\t{}", s(&r["flow_id"])));
        Ok(ExitCode::SUCCESS)
    }

    /// What the person is shown of a run before deciding about it: its state and steps.
    async fn probe_run(global: &Global, run: &str) -> Result<Value, reyin::Error> {
        let mut client = control::open(global, Need::Flow).await?;
        client.call("flow.run_status", json!({"run_id": run})).await
    }

    async fn confirm_run(
        global: &Global,
        args: &ArgMatches,
        terminal: &mut dyn Terminal,
    ) -> Result<ExitCode, reyin::Error> {
        let run = run_id_arg(args)?;
        let key = key_of(args)?;
        if !at_terminal(terminal) {
            return Ok(output::usage(
                global.json,
                "flow confirm-run needs a person at a terminal (standard input, output and error); it has no --yes. Nothing was changed",
            ));
        }
        let before = probe_run(global, &run).await?;
        if before["state"].as_str() != Some("awaiting_confirmation") {
            return Ok(output::usage(
                global.json,
                &format!(
                    "run {run} is {}, not waiting for a confirmation; nothing was changed",
                    safe::clean(before["state"].as_str().unwrap_or("unknown"), 40)
                ),
            ));
        }
        eprintln!("Run {run} is over a print cap and waiting:");
        for line in status_lines(&before) {
            eprintln!("{line}");
        }
        let prompt = format!(
            "Let run {run} continue and print what it is holding back?\nType the run id ({run}) to continue: "
        );
        match confirm_fresh(terminal, false, &prompt, &run) {
            Decision::LocalUser(proof) => {
                let mut client = control::open(global, Need::Flow).await?;
                let params = json!({"run_id": run, "idempotency_key": key});
                let result = send_confirm_run(&mut client, proof, params, &key).await?;
                emit(global, result, |r| {
                    outln!("{}\t{}", s(&r["run_id"]), s(&r["state"]));
                });
                Ok(ExitCode::SUCCESS)
            }
            Decision::Declined => Ok(output::usage(
                global.json,
                "not confirmed; the run keeps waiting",
            )),
            Decision::UnattendedYes | Decision::UnattendedNoTerminal => Ok(output::usage(
                global.json,
                "flow confirm-run needs a person at a terminal; nothing was changed",
            )),
        }
    }

    async fn resolve(
        global: &Global,
        args: &ArgMatches,
        terminal: &mut dyn Terminal,
    ) -> Result<ExitCode, reyin::Error> {
        let run = run_id_arg(args)?;
        let action = args
            .get_one::<String>("action")
            .map(String::as_str)
            .filter(|a| matches!(*a, "retry" | "skip"))
            .ok_or_else(|| usage("the action is retry or skip"))?
            .to_owned();
        let key = key_of(args)?;
        if !at_terminal(terminal) {
            return Ok(output::usage(
                global.json,
                "flow resolve needs a person at a terminal (standard input, output and error); it has no --yes. Nothing was changed",
            ));
        }
        let before = probe_run(global, &run).await?;
        if before["state"].as_str() != Some("interrupted") {
            return Ok(output::usage(
                global.json,
                &format!(
                    "run {run} is {}, not interrupted; nothing was changed",
                    safe::clean(before["state"].as_str().unwrap_or("unknown"), 40)
                ),
            ));
        }
        eprintln!("Run {run}:");
        for line in status_lines(&before) {
            eprintln!("{line}");
        }
        if action == "retry" {
            eprintln!(
                "WARNING: retry runs the interrupted step again. If that step had already sent its label to the printer before it stopped, the label can print twice."
            );
        } else {
            eprintln!(
                "skip ends the interrupted step without running it again. A label it already sent stays printed; the run goes on with the next step."
            );
        }
        let prompt = format!("{action} run {run}?\nType the run id ({run}) to continue: ");
        match confirm_fresh(terminal, false, &prompt, &run) {
            Decision::LocalUser(proof) => {
                let mut client = control::open(global, Need::Flow).await?;
                let params = confirmed(
                    json!({"run_id": run, "action": action, "idempotency_key": key}),
                    proof,
                );
                let result = client.mutate("flow.resolve_run", params, &key).await?;
                emit(global, result, |r| {
                    outln!("{}\t{}", s(&r["run_id"]), s(&r["state"]));
                    if r["batches_untouched"].as_bool() == Some(true) {
                        outln!("a batch the skipped step made is untouched");
                    }
                });
                Ok(ExitCode::SUCCESS)
            }
            Decision::Declined => Ok(output::usage(
                global.json,
                "not confirmed; the run is unchanged",
            )),
            Decision::UnattendedYes | Decision::UnattendedNoTerminal => Ok(output::usage(
                global.json,
                "flow resolve needs a person at a terminal; nothing was changed",
            )),
        }
    }

    #[cfg(test)]
    mod tests {
        #![allow(clippy::unwrap_used)]
        use super::*;

        fn matches_of(args: &[&str]) -> ArgMatches {
            crate::args::command()
                .try_get_matches_from(args)
                .unwrap()
                .subcommand()
                .unwrap()
                .1
                .subcommand()
                .unwrap()
                .1
                .clone()
        }

        /// The code of this module, comments removed, before its test module.
        fn code() -> String {
            let text = std::fs::read_to_string(
                std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/commands/flow.rs"),
            )
            .unwrap();
            let code = text.split("#[cfg(test)]").next().unwrap().to_owned();
            code.lines()
                .filter(|l| !l.trim_start().starts_with("//"))
                .collect::<Vec<_>>()
                .join("\n")
        }

        /// The methods that approve or continue something on a person's word are named in one
        /// function each, and that function takes the proof of the typed confirmation by
        /// value. A second caller (one that skips the question) fails this scan; the proof's
        /// type, which only `origin::confirm` can make, is the real control.
        #[test]
        fn approval_and_confirm_run_are_sent_by_one_function_that_takes_the_proof() {
            let code = code();
            for (method, function) in [
                ("flow.approve_import", "fn send_approval("),
                ("flow.confirm_run", "fn send_confirm_run("),
            ] {
                let needle = format!("\"{method}\"");
                assert_eq!(code.matches(&needle).count(), 1, "{method}");
                let at = code.find(&needle).unwrap();
                let start = code[..at].rfind("async fn ").unwrap();
                let head = &code[start..at];
                assert!(head.contains(function), "{method} is not in {function}");
                assert!(head.contains("proof: TypedConfirmation"), "{head}");
                // The same function writes the daemon's `confirm` member, through the one
                // function that may (`control::confirmed`), from the proof it was given.
                let body = &code[start..];
                let body = &body[..body.find("\n    }\n").unwrap()];
                assert!(
                    body.contains("confirmed(params, proof)"),
                    "{method}: {body}"
                );
            }
            // `resolve` reaches the daemon's member only through `control::confirmed`.
            assert!(code.contains("confirmed(\n"), "resolve must use confirmed(");
            assert_eq!(code.matches("\"flow.resolve_run\"").count(), 1);
        }

        /// `flow.rs` creates no file; the files of the flow commands are in `flowfile.rs`.
        #[test]
        fn the_flow_commands_create_a_file_only_for_an_export() {
            let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/commands");
            let code = code();
            for word in ["create_new(", "OpenOptions", "File::create", "fs::write"] {
                assert!(!code.contains(word), "flow.rs names {word}");
            }
            let text = std::fs::read_to_string(root.join("flowfile.rs")).unwrap();
            let file = text.split("#[cfg(test)]").next().unwrap();
            assert_eq!(file.matches("create_new(true)").count(), 1);
            assert!(!file.contains("fs::write") && !file.contains("File::create"));
        }

        #[test]
        fn bind_flags_become_the_three_groups() {
            let m = matches_of(&[
                "reyin",
                "flow",
                "import",
                "f.json",
                "--bind",
                "connection:shop=my-shop",
                "--bind",
                "printer:label-printer=label-printer",
                "--bind",
                "template:shipping-label=shipping-label",
            ]);
            let b = bindings_of(&m).unwrap();
            assert_eq!(b["connections"]["shop"], "my-shop");
            assert_eq!(b["printers"]["label-printer"], "label-printer");
            assert_eq!(b["templates"]["shipping-label"], "shipping-label");
            let none = bindings_of(&matches_of(&["reyin", "flow", "import", "f.json"])).unwrap();
            assert_eq!(
                none,
                json!({"connections": {}, "printers": {}, "templates": {}})
            );
        }

        #[test]
        fn bad_bind_flags_are_usage_errors() {
            for bad in [
                "shop=shop",
                "connection:shop",
                "connection:=x",
                "connection:Shop=x",
                "connection:local=x",
                "connection:shop=Not_A_Connection",
                "queue:shop=x",
                "printer:p=has space",
                "printer:p=",
            ] {
                let m = matches_of(&["reyin", "flow", "import", "f.json", "--bind", bad]);
                assert!(bindings_of(&m).is_err(), "{bad}");
            }
            let twice = matches_of(&[
                "reyin",
                "flow",
                "import",
                "f.json",
                "--bind",
                "connection:shop=a",
                "--bind",
                "connection:shop=b",
            ]);
            assert!(bindings_of(&twice).is_err());
        }

        #[test]
        fn the_held_revision_is_taken_from_either_reply_shape_and_must_be_consistent() {
            let hash = "ab".repeat(32);
            let held = json!({"state": "imported_inactive", "revision": 3,
                "summary": {"hash": hash, "prints": true}, "summary_hash": hash});
            assert_eq!(held_of(&held, "f").unwrap().0, 3);
            let both = json!({"state": "active_revision", "revision": 2, "held": held});
            assert_eq!(held_of(&both, "f").unwrap().2, hash);
            assert!(held_of(&json!({"state": "active_revision", "held": null}), "f").is_err());
            // A summary whose own hash is not the hash named is refused.
            let mut wrong = held.clone();
            wrong["summary"]["hash"] = json!("cd".repeat(32));
            assert!(held_of(&wrong, "f").is_err());
            let mut short = held.clone();
            short["summary_hash"] = json!("ab");
            short["summary"]["hash"] = json!("ab");
            assert!(held_of(&short, "f").is_err());
            let mut huge = held;
            huge["revision"] = json!(u64::MAX);
            assert!(held_of(&huge, "f").is_err());
        }

        #[test]
        fn history_keeps_only_the_known_fields() {
            let kept = history_only(&json!({"runs": [{"run_id": "r", "state": "failed",
                "trigger_kind": "manual", "payload": "CANARY", "body": "CANARY",
                "excerpt": null}], "next_cursor": null, "extra": "CANARY"}));
            let text = kept.to_string();
            assert!(!text.contains("CANARY"), "{text}");
            assert_eq!(kept["runs"][0]["run_id"], "r");
        }

        #[test]
        fn an_empty_excerpt_is_not_shown_and_a_returned_one_is_cleaned() {
            assert!(shown_excerpt(&Value::Null).is_none());
            assert!(shown_excerpt(&json!({})).is_none());
            let shown = shown_excerpt(&json!({"name": "a\u{1b}[2J"})).unwrap();
            assert!(shown.chars().all(|c| !c.is_control()), "{shown:?}");
        }

        #[test]
        fn the_summary_lines_show_copies_and_notify_text_and_the_steps_in_order() {
            let lines = summary_lines(&json!({
                "trigger": {"kind": "manual"}, "printers": [], "templates": [],
                "prints": true, "copies_total": 4,
                "print_steps": [{"step": "a", "kind": "print_label", "copies": 3},
                                {"step": "b", "kind": "print_label", "copies": 1}],
                "notifications": [{"step": "tell", "connection": "local",
                                   "message": "hi \u{1b}[2J"}],
                "hash": "abc"
            }))
            .join("\n");
            for needle in [
                "print-step\ta\tprint_label\tcopies\t3",
                "copies-total\t4",
                "notify\ttell\tlocal\thi ",
            ] {
                assert!(lines.contains(needle), "{needle} in {lines}");
            }
            assert!(
                !lines.contains('\u{1b}'),
                "controls are written out: {lines:?}"
            );
            let steps = step_lines(&json!({"steps": [
                {"id": "first", "kind": "print_label", "name": "Print"},
                {"id": "second", "kind": "notify"}]}));
            assert_eq!(
                steps,
                [
                    "step\t1\tfirst\tprint_label\tPrint",
                    "step\t2\tsecond\tnotify\t-"
                ]
            );
        }

        #[test]
        fn list_rows_say_held_and_approval_required() {
            assert_eq!(
                list_note(&json!({"state": "imported_inactive"})),
                "\theld, awaiting approval"
            );
            assert_eq!(
                list_note(&json!({"state": "active_revision", "approved": false, "held": false})),
                "\tapproval-required"
            );
            assert_eq!(
                list_note(&json!({"state": "active_revision", "approved": true, "held": true})),
                "\theld"
            );
            assert_eq!(
                list_note(&json!({"state": "active_revision", "approved": true})),
                ""
            );
        }

        #[test]
        fn the_summary_lines_name_the_mapping_and_the_hash() {
            let lines = summary_lines(&json!({
                "trigger": {"kind": "webhook", "connection": "shop", "topic": "orders/paid"},
                "printers": ["p"], "templates": ["t"],
                "destinations": [{"alias": "crm", "kind": "x", "requests": ["POST /a"]}],
                "outbound_fields": [{"destination": "crm", "path": "trigger.payload.name"}],
                "step_kinds": {"print_label": 1}, "prints": true, "max_prints_per_run": 5,
                "renamed_connections": [{"alias": "shop", "host": "my-shop"}],
                "notices": ["QR-CONTENT"], "hash": "abc"
            }))
            .join("\n");
            for needle in [
                "renamed-connection\tshop\tbecomes\tmy-shop",
                "leaves-the-machine\tcrm\ttrigger.payload.name",
                "destination\tcrm",
                "max-prints-per-run\t5",
                "notice\tQR-CONTENT",
                "summary-hash\tabc",
            ] {
                assert!(lines.contains(needle), "{needle} in {lines}");
            }
        }
    }
}
