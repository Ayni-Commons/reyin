//! `reyin hooks ...`: the inbound webhook listener, its connections and their deliveries.
//!
//! Everything here goes through the daemon's control socket (`control.rs`); no command opens a
//! store, and nothing prints a secret, a delivery body or a header (the daemon's listing has
//! none; this client keeps only the metadata fields it knows).
//!
//! Three commands change what runs and are checked by who asks:
//!
//! * `quarantine` stops a connection and needs no confirmation (like `automation pause`).
//! * `release` is meant for a person: a typed confirmation on a terminal, no `--yes`; the
//!   daemon's `confirm` member is sent only after it. The member is asserted by
//!   this client: the check stops pipes, cron jobs, flags, environment variables, flows and
//!   webhooks, not a program that allocates a pseudo-terminal or calls the control API as the
//!   same user.
//! * `purge` drops pending deliveries for good, so it states how many will not print and wants
//!   a typed confirmation, or `--yes` for a script. It always sends an idempotency key.

use std::process::ExitCode;

use clap::ArgMatches;

use crate::Global;

/// `reyin hooks ...`.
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
    use serde_json::{Map, Value, json};

    use crate::Global;
    use crate::commands::control::{
        self, Client, Need, check_connection_name, confirmed, emit, key_of,
    };
    use crate::origin::{Decision, Terminal, confirm_fresh};
    use crate::output;
    use crate::parse::usage;

    /// The most delivery rows the CLI asks for in one page (the specification's cap).
    const MAX_PAGE: u32 = 100;

    /// The most pages read to count pending deliveries before a purge (the daemon holds at
    /// most 1,024 pending deliveries, so this is never reached in practice).
    const MAX_COUNT_PAGES: usize = 20;

    /// The metadata fields of one delivery row. Nothing else is kept from a reply.
    const ROW_FIELDS: [&str; 6] = [
        "delivery_id",
        "topic",
        "received_at",
        "state",
        "body_bytes",
        "body_sha256",
    ];

    pub(super) async fn run(
        global: &Global,
        sub: &ArgMatches,
        terminal: &mut dyn Terminal,
    ) -> Result<ExitCode, reyin::Error> {
        match sub.subcommand() {
            Some(("status", _)) => status(global).await,
            Some(("check-secret", args)) => check_secret(global, args).await,
            Some(("deliveries", args)) => deliveries(global, args).await,
            Some(("purge", args)) => purge(global, args, terminal).await,
            Some(("poll", args)) => poll(global, args).await,
            Some(("quarantine", args)) => quarantine(global, args).await,
            Some(("release", args)) => release(global, args, terminal).await,
            Some(("connections", args)) => connections(global, args).await,
            _ => Ok(output::usage(global.json, "hooks needs an action")),
        }
    }

    fn name_arg(args: &ArgMatches) -> Result<String, reyin::Error> {
        let name = args
            .get_one::<String>("name")
            .ok_or_else(|| usage("a connection name is required"))?;
        check_connection_name(name)?;
        Ok(name.clone())
    }

    fn yes_no(value: &Value) -> &'static str {
        if value.as_bool().unwrap_or(false) {
            "yes"
        } else {
            "no"
        }
    }

    /// The pending count of one `hooks.status` connection: "N or more" when the daemon says its
    /// scan stopped at the cap (`queue_depth_capped`; an older daemon leaves it out: exact); a capped
    /// zero is "not counted".
    fn queue_count(c: &Value) -> String {
        let n = c["queue_depth"].as_u64().unwrap_or(0);
        let capped = c["queue_depth_capped"].as_bool().unwrap_or(false);
        if capped && n == 0 {
            "not counted".to_owned()
        } else if capped {
            format!("{n} or more")
        } else {
            n.to_string()
        }
    }

    // ---- reading ------------------------------------------------------------------------

    async fn status(global: &Global) -> Result<ExitCode, reyin::Error> {
        let mut client = control::open(global, Need::Hooks).await?;
        let result = client.call("hooks.status", json!({})).await?;
        emit(global, result, |r| {
            let listener = &r["listener"];
            println!(
                "listener\t{}\ttls\t{}",
                listener["bind"].as_str().unwrap_or("-"),
                yes_no(&listener["tls"])
            );
            for c in r["connections"].as_array().into_iter().flatten() {
                let rejected: u64 = c["rejected"]
                    .as_object()
                    .map(|m| m.values().filter_map(Value::as_u64).sum())
                    .unwrap_or(0);
                println!(
                    "connection\t{}\taccepted\t{}\tduplicate\t{}\trejected\t{}\tqueue\t{}\tsecret\t{}",
                    c["connection"].as_str().unwrap_or("?"),
                    c["accepted"].as_u64().unwrap_or(0),
                    c["duplicate"].as_u64().unwrap_or(0),
                    rejected,
                    queue_count(c),
                    if c["secret_ok"].as_bool().unwrap_or(false) {
                        "ok"
                    } else {
                        "missing"
                    },
                );
            }
            for w in r["warnings"].as_array().into_iter().flatten() {
                println!("warning\t{}", w.as_str().unwrap_or(""));
            }
        });
        Ok(ExitCode::SUCCESS)
    }

    async fn check_secret(global: &Global, args: &ArgMatches) -> Result<ExitCode, reyin::Error> {
        let name = name_arg(args)?;
        let mut client = control::open(global, Need::Hooks).await?;
        let result = client
            .call("hooks.check_secret", json!({"connection": name}))
            .await?;
        let readable = result["resolvable"].as_bool().unwrap_or(false);
        emit(global, result, |r| {
            if readable {
                println!(
                    "{name}: the secret is readable ({} value(s))",
                    r["values"].as_u64().unwrap_or(0)
                );
            } else {
                println!("{name}: the secret cannot be read");
            }
        });
        // A check that fails is a nonzero exit, so a script can gate on it.
        Ok(if readable {
            ExitCode::SUCCESS
        } else {
            ExitCode::from(1)
        })
    }

    async fn deliveries(global: &Global, args: &ArgMatches) -> Result<ExitCode, reyin::Error> {
        let name = name_arg(args)?;
        let mut params = Map::new();
        params.insert("connection".into(), json!(name));
        if let Some(topic) = args.get_one::<String>("topic") {
            if topic.is_empty() || topic.len() > 128 {
                return Err(usage("--topic is 1 to 128 characters"));
            }
            params.insert("topic".into(), json!(topic));
        }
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
                return Err(usage(
                    "--state is pending, handed_off, done, dropped or dropped_<reason>",
                ));
            }
        }
        if !states.is_empty() {
            params.insert("states".into(), json!(states));
        }
        let limit = args.get_one::<u32>("limit").copied().unwrap_or(50);
        if !(1..=MAX_PAGE).contains(&limit) {
            return Err(usage("--limit is 1 to 100"));
        }
        params.insert("limit".into(), json!(limit));
        if let Some(cursor) = args.get_one::<String>("cursor") {
            if cursor.is_empty() || cursor.len() > 20 || !cursor.bytes().all(|b| b.is_ascii_digit())
            {
                return Err(usage("--cursor is the number a previous page returned"));
            }
            params.insert("cursor".into(), json!(cursor));
        }
        let mut client = control::open(global, Need::Hooks).await?;
        let result = client
            .call("hooks.deliveries", Value::Object(params))
            .await?;
        let kept = metadata_only(&result);
        emit(global, kept, |r| {
            for row in r["deliveries"].as_array().into_iter().flatten() {
                println!(
                    "{}\t{}\t{}\t{}\t{}",
                    row["delivery_id"].as_str().unwrap_or("?"),
                    row["topic"].as_str().unwrap_or("?"),
                    row["received_at"].as_u64().unwrap_or(0),
                    row["state"].as_str().unwrap_or("?"),
                    row["body_bytes"].as_u64().unwrap_or(0),
                );
            }
            if let Some(next) = r["next_cursor"].as_str() {
                println!("next-cursor\t{next}");
            }
        });
        Ok(ExitCode::SUCCESS)
    }

    /// The deliveries document reduced to the metadata fields this client knows: whatever
    /// else a reply carries (a body, a header) is not shown, in either output mode.
    pub(super) fn metadata_only(result: &Value) -> Value {
        let rows: Vec<Value> = result["deliveries"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|row| {
                let mut kept = Map::new();
                for key in ROW_FIELDS {
                    if let Some(v) = row.get(key).filter(|v| !v.is_object() && !v.is_array()) {
                        kept.insert(key.to_owned(), v.clone());
                    }
                }
                Value::Object(kept)
            })
            .collect();
        let next = result["next_cursor"]
            .as_str()
            .map_or(Value::Null, |c| json!(c));
        json!({"deliveries": rows, "next_cursor": next})
    }

    async fn connections(global: &Global, args: &ArgMatches) -> Result<ExitCode, reyin::Error> {
        let mut client = control::open(global, Need::Flow).await?;
        if let Some(name) = args.get_one::<String>("name") {
            check_connection_name(name)?;
            if args.contains_id("limit") || args.contains_id("cursor") {
                return Err(usage(
                    "--limit and --cursor page the list; they do not go with a NAME",
                ));
            }
            let result = client
                .call("connection.get", json!({"connection": name}))
                .await?;
            emit(global, result, |r| {
                println!("connection\t{}", r["connection"].as_str().unwrap_or("?"));
                println!("preset\t{}", r["preset"].as_str().unwrap_or("?"));
                println!("quarantined\t{}", yes_no(&r["quarantined"]));
                println!("route\t{}", r["route"].as_str().unwrap_or("?"));
                if let Some(secrets) = r["secret_present"].as_object() {
                    for (secret, present) in secrets {
                        println!("secret\t{secret}\t{}", yes_no(present));
                    }
                }
                for topic in r["topics"].as_array().into_iter().flatten() {
                    println!("flow\t{}", topic.as_str().unwrap_or("?"));
                }
            });
            return Ok(ExitCode::SUCCESS);
        }
        let mut params = Map::new();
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
        let result = client
            .call("connection.list", Value::Object(params))
            .await?;
        emit(global, result, |r| {
            for c in r["connections"].as_array().into_iter().flatten() {
                println!(
                    "{}\t{}\tsecret\t{}\tflows\t{}",
                    c["connection"].as_str().unwrap_or("?"),
                    c["preset"].as_str().unwrap_or("?"),
                    yes_no(&c["secret_present"]),
                    c["flows"].as_u64().unwrap_or(0),
                );
            }
            if let Some(next) = r["next_cursor"].as_str() {
                println!("next-cursor\t{next}");
            }
        });
        Ok(ExitCode::SUCCESS)
    }

    // ---- changing -----------------------------------------------------------------------

    async fn poll(global: &Global, args: &ArgMatches) -> Result<ExitCode, reyin::Error> {
        let name = name_arg(args)?;
        let topic = args
            .get_one::<String>("topic")
            .ok_or_else(|| usage("a topic is required"))?;
        if topic.is_empty() || topic.len() > 128 {
            return Err(usage("the topic is 1 to 128 characters"));
        }
        let key = key_of(args)?;
        let mut client = control::open(global, Need::Hooks).await?;
        let result = client
            .mutate(
                "hooks.poll_now",
                json!({"connection": name, "topic": topic, "idempotency_key": key}),
                &key,
            )
            .await?;
        emit(global, result, |_| println!("poll of {name} started"));
        Ok(ExitCode::SUCCESS)
    }

    async fn quarantine(global: &Global, args: &ArgMatches) -> Result<ExitCode, reyin::Error> {
        let name = name_arg(args)?;
        let key = key_of(args)?;
        let mut client = control::open(global, Need::Flow).await?;
        let result = client
            .mutate(
                "connection.quarantine",
                json!({"connection": name, "idempotency_key": key}),
                &key,
            )
            .await?;
        emit(global, result, |_| {
            println!(
                "quarantined {name}: its deliveries do not run until `reyin hooks release {name}`"
            );
        });
        Ok(ExitCode::SUCCESS)
    }

    async fn release(
        global: &Global,
        args: &ArgMatches,
        terminal: &mut dyn Terminal,
    ) -> Result<ExitCode, reyin::Error> {
        let name = name_arg(args)?;
        let key = key_of(args)?;
        if !terminal.is_interactive() {
            return Ok(output::usage(
                global.json,
                "hooks release needs a person at a terminal (standard input and output); it has no --yes. Nothing was changed",
            ));
        }
        // Fail early (and learn that the connection exists) before asking. The connection is
        // not kept: a person may take longer to type than the daemon keeps it open.
        let mut probe = control::open(global, Need::Flow).await?;
        probe
            .call("connection.get", json!({"connection": name}))
            .await?;
        drop(probe);
        let expected = format!("RELEASE {name}");
        let prompt = format!(
            "Release {name} from quarantine? Its deliveries and flows run again.\nType {expected} to continue: "
        );
        match confirm_fresh(terminal, false, &prompt, &expected) {
            Decision::LocalUser(proof) => {
                let mut client = control::open(global, Need::Flow).await?;
                let params = confirmed(json!({"connection": name, "idempotency_key": key}), proof);
                let result = client.mutate("connection.release", params, &key).await?;
                emit(global, result, |_| println!("released {name}"));
                Ok(ExitCode::SUCCESS)
            }
            Decision::Declined => Ok(output::usage(
                global.json,
                "not confirmed; the connection stays quarantined",
            )),
            Decision::UnattendedYes | Decision::UnattendedNoTerminal => Ok(output::usage(
                global.json,
                "hooks release needs a person at a terminal; nothing was changed",
            )),
        }
    }

    // ---- purge --------------------------------------------------------------------------

    /// The `before` of a purge the person is asked about, when none is given: the end of the
    /// current second. The daemon compares
    /// receive times with `before` strictly, and a delivery that arrived in this second has
    /// a time inside it, so the second after is the earliest bound that includes it. The
    /// bound is fixed before the count, so a delivery that arrives while the person types is
    /// not purged.
    fn default_before() -> u64 {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs() + 1)
    }

    /// How many pending deliveries a purge of `name` (or of every connection) received
    /// before `before` would drop, read from the daemon's metadata listing. `None` when the
    /// daemon could not say (no listener, so no connections to list).
    async fn count_pending(
        client: &mut Client,
        name: Option<&str>,
        before: u64,
    ) -> Result<Option<(u64, bool)>, reyin::Error> {
        let names: Vec<String> = match name {
            Some(n) => vec![n.to_owned()],
            None => match client.call("hooks.status", json!({})).await {
                Ok(status) => status["connections"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|c| c["connection"].as_str().map(str::to_owned))
                    .collect(),
                Err(error) if error.code == reyin::ErrorCode::ETransportBusy => return Ok(None),
                Err(error) => return Err(error),
            },
        };
        let mut count = 0u64;
        let mut pages = 0usize;
        for connection in names {
            let mut cursor: Option<String> = None;
            loop {
                if pages >= MAX_COUNT_PAGES {
                    return Ok(Some((count, true)));
                }
                pages += 1;
                let mut params = Map::new();
                params.insert("connection".into(), json!(connection));
                params.insert("states".into(), json!(["pending"]));
                params.insert("limit".into(), json!(MAX_PAGE));
                if let Some(c) = &cursor {
                    params.insert("cursor".into(), json!(c));
                }
                let page = client
                    .call("hooks.deliveries", Value::Object(params))
                    .await?;
                count += page["deliveries"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter(|row| row["received_at"].as_u64().is_some_and(|t| t < before))
                    .count() as u64;
                match page["next_cursor"].as_str() {
                    Some(next) => cursor = Some(next.to_owned()),
                    None => break,
                }
            }
        }
        Ok(Some((count, false)))
    }

    /// The text a person reads before a purge. States the number of pending deliveries that
    /// will become `dropped_operator` and therefore not print.
    pub(super) fn purge_prompt(
        scope: &str,
        pending: Option<(u64, bool)>,
        before: u64,
        expected: &str,
    ) -> String {
        let pending_line = match pending {
            Some((n, false)) => {
                format!("{n} pending deliveries become dropped_operator and will not print.")
            }
            Some((n, true)) => format!(
                "At least {n} pending deliveries become dropped_operator and will not print."
            ),
            None => "The number of pending deliveries could not be read; any that are pending become dropped_operator and will not print.".to_owned(),
        };
        format!(
            "Purge the stored bodies of {scope} received before unix time {before}?\n{pending_line}\nRows and duplicate keys stay; the bodies are gone for good.\nType {expected} to continue: "
        )
    }

    async fn purge(
        global: &Global,
        args: &ArgMatches,
        terminal: &mut dyn Terminal,
    ) -> Result<ExitCode, reyin::Error> {
        let name = match args.get_one::<String>("name") {
            Some(n) => {
                check_connection_name(n)?;
                Some(n.clone())
            }
            None => None,
        };
        let given = match args.get_one::<u64>("before") {
            Some(b) if *b > 4_102_444_800 => {
                return Err(usage("--before is Unix seconds up to the year 2100"));
            }
            Some(b) => Some(*b),
            None => None,
        };
        let key = key_of(args)?;
        let yes = args.get_flag("yes");
        if !yes && !terminal.is_interactive() {
            return Ok(output::usage(
                global.json,
                "hooks purge needs a terminal to confirm, or --yes. Nothing was purged",
            ));
        }
        let mut probe = control::open(global, Need::Hooks).await?;
        // The cutoff the person is shown. With `--yes` and no `--before` none is sent: the
        // daemon uses "now", and a retry with the same key then repeats the same request (a
        // cutoff taken from the clock would differ between the two and be refused).
        let mut cutoff = given;
        let decision = if yes {
            drop(probe);
            confirm_fresh(terminal, true, "", "")
        } else {
            let before = given.unwrap_or_else(default_before);
            cutoff = Some(before);
            let pending = count_pending(&mut probe, name.as_deref(), before).await?;
            let scope = name
                .as_deref()
                .map_or_else(|| "all connections".to_owned(), str::to_owned);
            let expected = format!("PURGE {}", name.as_deref().unwrap_or("ALL"));
            let prompt = purge_prompt(&scope, pending, before, &expected);
            // The connection is dropped while the person types (the daemon closes idle ones).
            drop(probe);
            confirm_fresh(terminal, false, &prompt, &expected)
        };
        match decision {
            Decision::LocalUser(_) | Decision::UnattendedYes => {}
            Decision::Declined => {
                return Ok(output::usage(
                    global.json,
                    "not confirmed; nothing was purged",
                ));
            }
            Decision::UnattendedNoTerminal => {
                return Ok(output::usage(
                    global.json,
                    "hooks purge needs a terminal to confirm, or --yes. Nothing was purged",
                ));
            }
        }
        let mut params = Map::new();
        if let Some(before) = cutoff {
            params.insert("before".into(), json!(before));
        }
        params.insert("idempotency_key".into(), json!(key));
        if let Some(n) = &name {
            params.insert("connection".into(), json!(n));
        }
        let mut client = control::open(global, Need::Hooks).await?;
        let result = client
            .mutate("hooks.purge", Value::Object(params), &key)
            .await?;
        emit(global, result, |r| {
            println!(
                "purged {} bodies; {} pending deliveries were dropped and will not print",
                r["purged"].as_u64().unwrap_or(0),
                r["dropped"].as_u64().unwrap_or(0),
            );
            // A cutoff taken from the clock differs on every run: to repeat this purge with
            // the same key the cutoff must be given.
            if let (Some(n), None) = (cutoff, given) {
                println!("cutoff: unix time {n} (to repeat this purge, pass --before {n})");
            }
        });
        Ok(ExitCode::SUCCESS)
    }

    #[cfg(test)]
    mod tests {
        #![allow(clippy::unwrap_used)]
        use super::*;

        #[test]
        fn the_purge_prompt_states_the_pending_count() {
            let p = purge_prompt("shop", Some((3, false)), 100, "PURGE shop");
            assert!(p.contains("3 pending deliveries become dropped_operator and will not print"));
            assert!(p.contains("PURGE shop"));
            let p = purge_prompt("all connections", Some((20, true)), 100, "PURGE ALL");
            assert!(p.contains("At least 20 pending"));
            let p = purge_prompt("all connections", None, 100, "PURGE ALL");
            assert!(p.contains("could not be read"));
        }

        #[test]
        fn a_capped_queue_reads_or_more_and_a_missing_flag_is_exact() {
            assert_eq!(queue_count(&json!({"queue_depth": 3})), "3");
            let below = json!({"queue_depth": 1023, "queue_depth_capped": false});
            assert_eq!(queue_count(&below), "1023");
            let at = json!({"queue_depth": 40, "queue_depth_capped": true});
            assert_eq!(queue_count(&at), "40 or more");
            let none = json!({"queue_depth": 0, "queue_depth_capped": true});
            assert_eq!(queue_count(&none), "not counted");
        }

        #[test]
        fn a_listing_keeps_only_metadata_fields() {
            let hostile = json!({
                "deliveries": [{
                    "delivery_id": "d1", "topic": "orders/paid", "received_at": 5,
                    "state": "pending", "body_bytes": 9, "body_sha256": "ab",
                    "body": "SECRET-BODY", "headers": {"x": "SECRET-HEADER"},
                    "topic_extra": ["x"]
                }],
                "next_cursor": null,
                "extra": "SECRET"
            });
            let kept = metadata_only(&hostile).to_string();
            assert!(!kept.contains("SECRET"), "{kept}");
            assert!(kept.contains("d1") && kept.contains("body_bytes"));
        }
    }
}
