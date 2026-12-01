//! Command handlers, grouped by the surface they touch.

pub(crate) mod automation;
pub(crate) mod batch;
pub(crate) mod content;
pub(crate) mod control;
pub(crate) mod flow;
#[cfg(unix)]
pub(crate) mod flowfile;
pub(crate) mod hooks;
pub(crate) mod inbox;
pub(crate) mod printers;
pub(crate) mod services;
pub(crate) mod setup;

use std::process::ExitCode;

use clap::ArgMatches;

use crate::Global;

/// Run the selected subcommand.
pub(crate) async fn run(
    global: &Global,
    name: &str,
    sub: &ArgMatches,
) -> Result<ExitCode, reyin::Error> {
    match name {
        "discover" => printers::discover(global, sub).await,
        "add" => printers::add(global, sub).await,
        "forget" => printers::forget(global, sub).await,
        "status" => printers::status(global, sub).await,
        "print" => printers::print(global, sub).await,
        "jobs" => printers::jobs(global, sub).await,
        "job" => printers::job(global, sub).await,
        "settings" => printers::settings(global, sub).await,
        "calibrate" => printers::calibrate(global, sub).await,
        "identify" => printers::identify(global, sub).await,
        "batch" => batch::run(global, sub).await,
        "setup" => setup::run(global, sub).await,
        "render" => content::render(global, sub).await,
        "qr" => content::qr(global, sub),
        "profile" => content::profile(global, sub),
        "template" => content::template(global, sub),
        "serve" => services::serve(global, sub).await,
        "daemon" => services::daemon(global, sub).await,
        "automation" => automation::run(global, sub).await,
        "hooks" => hooks::run(global, sub).await,
        "flow" => flow::run(global, sub).await,
        "inbox" => inbox::run(global, sub),
        "sim" => services::sim(global, sub).await,
        other => Ok(crate::output::usage(
            global.json,
            &format!("unknown command {other:?}"),
        )),
    }
}
