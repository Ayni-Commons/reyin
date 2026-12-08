//! Opt-in conformance run with the system ipptool, skipped when not installed.
//!
//! The suite exercises the real HTTP/1.1 server over loopback with the
//! shipped-like LocalOnly policy (plaintext loopback, anonymous, raw jobs off).
#![allow(clippy::unwrap_used)]

use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use reyin_ipp::auth::AuthPolicy;
use reyin_ipp::http::{ServeConfig, serve};
use reyin_ipp::jobs::{JobInfo, JobSink, JobState, SubmitError, SubmittedDocument};
use reyin_ipp::service::IppHandler;

#[derive(Default)]
struct MemorySink {
    jobs: Mutex<Vec<JobInfo>>,
}

impl JobSink for MemorySink {
    fn submit(
        &self,
        document: SubmittedDocument,
        job_id: Option<u32>,
    ) -> Result<JobInfo, SubmitError> {
        let mut jobs = self.jobs.lock().unwrap();
        let job_id = job_id.unwrap_or(jobs.len() as u32 + 1);
        // Stand-in for the core, for serialization only: it shows the server
        // hands the default media to the sink and writes the sink's state and
        // reasons into the response. The real core's behaviour is tested in
        // `crates/reyin/tests/ipp_server.rs`. A job named `refuse-me` is
        // refused with a reason.
        let (state, reasons) = if document.name == "refuse-me" {
            (JobState::Aborted, vec!["document-format-error".to_string()])
        } else if document.media.is_none() {
            (
                JobState::Aborted,
                vec!["resources-are-not-ready".to_string()],
            )
        } else {
            (JobState::Completed, Vec::new())
        };
        let info = JobInfo {
            job_id,
            state,
            name: document.name,
            owner: document.user,
            reasons,
        };
        jobs.push(info.clone());
        Ok(info)
    }

    fn cancel(&self, job_id: u32) -> Result<(), SubmitError> {
        let mut jobs = self.jobs.lock().unwrap();
        match jobs.iter_mut().find(|job| job.job_id == job_id) {
            Some(job) => {
                job.state = JobState::Canceled;
                Ok(())
            }
            None => Err(SubmitError::NotFound),
        }
    }

    fn info(&self, job_id: u32) -> Option<JobInfo> {
        self.jobs
            .lock()
            .unwrap()
            .iter()
            .find(|job| job.job_id == job_id)
            .cloned()
    }

    fn list(&self) -> Vec<JobInfo> {
        self.jobs.lock().unwrap().clone()
    }
}

fn ipptool_available() -> bool {
    Command::new("ipptool")
        .arg("--version")
        .output()
        .map(|output| output.status.success())
        .unwrap_or(false)
}

#[tokio::test]
async fn ipptool_conformance_suite_passes() {
    if !ipptool_available() {
        let required =
            std::env::var_os("REYIN_REQUIRE_IPPTOOL").is_some_and(|value| !value.is_empty());
        if required {
            panic!("ipptool is required (REYIN_REQUIRE_IPPTOOL) but was not found on PATH");
        }
        eprintln!("skipping ipptool conformance: ipptool is not installed");
        return;
    }
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    // The shipped LocalOnly policy: loopback plaintext, anonymous, raw jobs off.
    let policy = AuthPolicy {
        require_tls: false,
        allow_anonymous: true,
        allow_raw_jobs: false,
        users: Vec::new(),
    };
    let handler = Arc::new(IppHandler::with_policy(
        Arc::new(MemorySink::default()),
        policy,
    ));
    let config = ServeConfig {
        body_limit: 1024 * 1024,
        deadline: Duration::from_secs(30),
        ..ServeConfig::default()
    };
    let server = tokio::spawn(async move {
        serve(listener, None, config, handler).await.unwrap();
    });

    for test in [
        "get-printer-attributes.test",
        "validate-job.test",
        "print-job.test",
        "print-job-default-media-png.test",
        "print-job-default-media-jpeg.test",
        "print-job-default-media-pdf.test",
        "print-job-refused-reason.test",
        "get-jobs.test",
        "create-send-close.test",
    ] {
        let path = format!("tests/ipp/{test}");
        let uri = format!("ipp://127.0.0.1:{}/ipp/print", addr.port());
        let (success, stdout, stderr) = tokio::task::spawn_blocking(move || {
            let output = Command::new("ipptool")
                .args(["-tv", &uri, &path])
                .current_dir(env!("CARGO_MANIFEST_DIR"))
                .output()
                .unwrap();
            (
                output.status.success(),
                String::from_utf8_lossy(&output.stdout).into_owned(),
                String::from_utf8_lossy(&output.stderr).into_owned(),
            )
        })
        .await
        .unwrap();
        assert!(success, "ipptool {test} failed:\n{stdout}\n{stderr}");
    }
    server.abort();
}
