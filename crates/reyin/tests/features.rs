//! The facade features `data` and `batch` (FAC-1): which items exist for which feature set, the
//! readers behind `reyin::data`, the re-exports of `reyin::batch`, and the origin rule (the
//! facade never depends on or re-exports `reyin-local-origin`).
#![allow(clippy::unwrap_used, clippy::expect_used, missing_docs)]

mod facade {
    /// The enabled features decide which of the two modules exist. The same file builds under
    /// every feature set; the feature-matrix checks build each one.
    #[test]
    fn features_matrix() {
        #[cfg(feature = "batch")]
        {
            // `batch` implies `templates`, `render`, `formats` and `data`; a build with
            // `batch` alone must have them, or this does not compile.
            let _ = std::any::type_name::<reyin::templates::Engine>();
            let _ = std::any::type_name::<reyin::data::Table>();
            let _ = reyin::DocumentFormat::Png;
        }
        #[cfg(feature = "data")]
        {
            let _read = reyin::data::read;
            let _detect = reyin::data::detect;
            let _rank = reyin::data::rank_templates;
        }
        #[cfg(feature = "batch")]
        {
            let _plan = reyin::batch::plan_batch::<reyin::batch::CorePlanHost>;
        }
    }

    /// Neither feature is on by default: a plain `reyin` build links neither crate.
    #[test]
    fn data_and_batch_are_not_default_features() {
        let manifest =
            std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/Cargo.toml")).unwrap();
        let default = manifest
            .lines()
            .find(|l| l.starts_with("default = ["))
            .expect("default feature line");
        for feature in ["\"data\"", "\"batch\""] {
            assert!(!default.contains(feature), "{feature} is in `default`");
        }
        // `xlsx` stays out of `data` until the maintainers decide.
        let data = manifest
            .lines()
            .find(|l| l.starts_with("data = ["))
            .expect("data feature line");
        assert!(!data.contains("xlsx"));
    }

    /// The facade has no dependency edge to `reyin-local-origin`, and its sources name neither
    /// the crate nor its proof type. A person-start reaches a batch only as a `LocalUser`
    /// that the host builds from the engine's own token.
    #[test]
    fn has_no_proof_crate_dependency() {
        let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".to_owned());
        let manifest = concat!(env!("CARGO_MANIFEST_DIR"), "/Cargo.toml");
        let out = std::process::Command::new(cargo)
            .args([
                "metadata",
                "--no-deps",
                "--offline",
                "--format-version",
                "1",
            ])
            .args(["--manifest-path", manifest])
            .output()
            .unwrap();
        assert!(out.status.success(), "cargo metadata failed");
        let meta: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
        let package = meta["packages"]
            .as_array()
            .unwrap()
            .iter()
            .find(|p| p["name"] == "reyin")
            .expect("the reyin package");
        let deps = package["dependencies"].as_array().unwrap();
        assert!(deps.len() > 3, "the dependency list was not read");
        for dep in deps {
            let name = dep["name"].as_str().unwrap();
            assert_ne!(
                name, "reyin-local-origin",
                "direct dependency on the proof crate"
            );
        }

        fn scan(dir: &std::path::Path, hits: &mut Vec<String>) {
            for entry in std::fs::read_dir(dir).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    scan(&path, hits);
                } else if path.extension().is_some_and(|e| e == "rs") {
                    let text = std::fs::read_to_string(&path).unwrap();
                    let needles = [
                        ["reyin_lo", "cal_origin"].concat(),
                        ["Local", "UserProof"].concat(),
                    ];
                    for needle in &needles {
                        if text.contains(needle.as_str()) {
                            hits.push(format!("{} names {needle}", path.display()));
                        }
                    }
                }
            }
        }
        let mut hits = Vec::new();
        scan(
            &std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src"),
            &mut hits,
        );
        assert!(hits.is_empty(), "{hits:?}");
    }

    #[cfg(feature = "data")]
    #[test]
    fn data_reads_csv_and_json() {
        use reyin::data::{Format, ReadOptions, Source, read};

        let csv = read(
            Source::bytes(b"sku;qty\nA-1;4\nB-2;7\n"),
            &ReadOptions::for_format(Format::Csv),
        )
        .unwrap();
        assert_eq!(csv.headers, ["sku", "qty"]);
        assert_eq!(csv.rows.len(), 2);
        assert_eq!(csv.rows[1].cells[0].text, "B-2");

        let json = read(
            Source::bytes(br#"[{"sku":"A-1","qty":4},{"sku":"B-2","qty":7}]"#),
            &ReadOptions::for_format(Format::Json),
        )
        .unwrap();
        assert_eq!(json.rows.len(), 2);
        assert!(json.column("sku").is_some());

        // The format is never guessed.
        assert!(read(Source::bytes(b"a,b\n1,2\n"), &ReadOptions::default()).is_err());
    }

    #[cfg(feature = "batch")]
    #[test]
    fn batch_reexports_plan_and_queue() {
        use reyin::batch::{
            BatchConfig, BatchId, BatchState, CorePlanHost, CoreStore, Preview, Runner, pack_run,
            queue,
        };

        // The items are the `reyin-batch` items themselves, not wrappers.
        let _: fn(&reyin::Manager) -> CorePlanHost = CorePlanHost::new;
        let _ = std::any::type_name::<(Preview, Runner<CoreStore, reyin::batch::CoreRunnerHost>)>();
        let _: fn(&reyin::Manager, BatchConfig) -> Result<_, reyin::batch::BatchError> =
            pack_run::PackRuns::new;
        let _: fn(&reyin::Manager, BatchConfig) -> Result<_, reyin::batch::BatchError> =
            queue::QueueService::new;
        BatchConfig::default().validate().unwrap();
        let id = BatchId::new();
        assert_eq!(id.to_string().parse::<BatchId>().unwrap(), id);
        assert!(BatchState::Completed != BatchState::CompletedWithFailures);

        // The queue contract (D2) is wrapped by the pack service, over the same types.
        let _: fn(&reyin::batch::PackService) -> reyin::queue::QueueCapabilities =
            reyin::batch::PackService::queue_capabilities;
        let _ = std::any::type_name::<(queue::LabelRequest, reyin::queue::PictureJob)>();

        // The data crate is reachable beside it with the same types.
        let _: reyin::data::Limits = reyin::data::Limits::default();
    }

    /// The pack service wraps no person constructor: its code lines name neither the person
    /// type nor the proof crate, and the only plan-origin constructor they call is the
    /// unattended one. A person-start enters only as an origin the host passes in, as the
    /// generic hook of `start_pack_with`, and as a `LabelRequest` the caller already built
    /// with its typing proof (the source names no proof type).
    #[cfg(feature = "batch")]
    #[test]
    fn facade_wraps_no_person_constructor() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
        let needles = [
            ["Local", "User"].concat(),
            ["local", "_origin"].concat(),
            ["Local", "UserProof"].concat(),
        ];
        // Every `.rs` file under `src/` (the new files included), and the pack test file.
        fn walk(dir: &std::path::Path, out: &mut Vec<std::path::PathBuf>) {
            for entry in std::fs::read_dir(dir).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    walk(&path, out);
                } else if path.extension().is_some_and(|e| e == "rs") {
                    out.push(path);
                }
            }
        }
        let mut files = Vec::new();
        walk(&root.join("src"), &mut files);
        files.push(root.join("tests/pack_service.rs"));
        assert!(files.len() > 10, "the source tree was not walked");
        let files: Vec<String> = files
            .iter()
            .map(|f| f.strip_prefix(root).unwrap().display().to_string())
            .collect();
        let mut hits = Vec::new();
        for file in &files {
            let text = std::fs::read_to_string(root.join(file)).unwrap();
            for (n, line) in text.lines().enumerate() {
                // Doc and line comments are prose; only code lines count.
                let code = line.split("//").next().unwrap_or("");
                for needle in &needles {
                    if code.contains(needle.as_str()) {
                        hits.push(format!("{file}:{} names {needle}", n + 1));
                    }
                }
                if file.starts_with("src/") {
                    // A person's typing proof travels inside the caller's `LabelRequest`.
                    let proof = ["EditorTyped", "Proof"].concat();
                    if code.contains(proof.as_str()) {
                        hits.push(format!("{file}:{} names {proof}", n + 1));
                    }
                    let mut rest = code;
                    while let Some(at) = rest.find("PlanOrigin::") {
                        let after = &rest[at + "PlanOrigin::".len()..];
                        if !after.starts_with("unattended") {
                            hits.push(format!("{file}:{} builds a plan origin", n + 1));
                        }
                        rest = after;
                    }
                }
            }
        }
        assert!(hits.is_empty(), "{hits:?}");
    }

    /// The pack service's test hooks and the token-free queue wrappers exist only with the
    /// non-default `test-util` feature, which forwards to `reyin-batch`'s own test hooks.
    #[test]
    fn test_hooks_are_behind_the_test_util_feature() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
        let manifest = std::fs::read_to_string(root.join("Cargo.toml")).unwrap();
        let default = manifest
            .lines()
            .find(|l| l.starts_with("default = ["))
            .unwrap();
        assert!(!default.contains("test-util"));
        let test_util = manifest
            .lines()
            .find(|l| l.starts_with("test-util = ["))
            .expect("test-util feature line");
        assert_eq!(
            test_util, "test-util = [\"reyin-batch?/test-util\"]",
            "the facade forwards test-util to reyin-batch"
        );
        let text = std::fs::read_to_string(root.join("src/batch/pack_service.rs")).unwrap();
        let lines: Vec<&str> = text.lines().collect();
        fn assert_behind(lines: &[&str], signature: &str, attribute: &str) {
            let at = lines
                .iter()
                .position(|l| l.contains(signature))
                .unwrap_or_else(|| panic!("{signature} not found"));
            assert!(
                lines[at.saturating_sub(4)..at]
                    .iter()
                    .any(|l| l.trim() == attribute),
                "{signature} is not behind {attribute}"
            );
        }
        for name in [
            "live_handles",
            "delay_calls_for_tests",
            "panic_next_tick_for_tests",
        ] {
            assert_behind(
                &lines,
                &format!("pub fn {name}("),
                "#[cfg(feature = \"test-util\")]",
            );
        }
        // The token-free queue wrappers are async, and tests may use them too.
        for name in ["queue_print_all", "queue_resume_group"] {
            assert_behind(
                &lines,
                &format!("pub async fn {name}("),
                "#[cfg(any(test, feature = \"test-util\"))]",
            );
        }
    }
}
