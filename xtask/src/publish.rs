//! Leaf-first crate publication order and local `cargo package` verification.
//!
//! The order is derived from `cargo metadata` path dependencies, never from a
//! hand-maintained list: a crate is published only after every workspace crate it
//! depends on. The `package-check` command then runs `cargo package` over the
//! publishable set in that order and fails on the first broken crate.
//!
//! Why the staging patches: before the first release the reyin crates are not on
//! crates.io, so Cargo refuses to prepare any package whose versioned path
//! dependencies cannot be resolved from the registry. For a crate that is not
//! registry-ready yet, this command passes `patch.crates-io.<dep>.path` entries
//! for the crate's direct workspace dependencies and uses `--no-verify`: the
//! prepared manifest, dependency resolution and `.crate` contents are checked,
//! but the extracted-crate build is left to the maintainers' post-publication run.
//! Registry-ready leaf crates (no workspace dependencies at all) are packaged
//! with full verification and no patches.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};

use serde::Deserialize;

/// crates.io rejects a `.crate` larger than 10 MiB.
const CRATES_IO_MAX_CRATE_BYTES: u64 = 10 * 1024 * 1024;

#[derive(Deserialize)]
struct Metadata {
    packages: Vec<Package>,
    workspace_members: Vec<String>,
}

#[derive(Deserialize)]
struct Package {
    id: String,
    name: String,
    version: String,
    manifest_path: PathBuf,
    publish: Option<Vec<String>>,
    dependencies: Vec<Dependency>,
}

#[derive(Deserialize)]
struct Dependency {
    req: String,
    kind: Option<String>,
    path: Option<PathBuf>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum DepKind {
    Normal,
    Dev,
    Build,
}

struct WorkspacePackage {
    version: String,
    publishable: bool,
    /// Direct workspace path dependencies that survive into the published
    /// manifest (versioned): `(name, directory)`.
    registry_deps: Vec<(String, PathBuf)>,
    /// Workspace packages that must be published before this one.
    dependencies: BTreeSet<String>,
}

struct Plan {
    /// Leaf-first publication order over the publishable workspace crates.
    order: Vec<String>,
    /// Crates with no workspace dependency at all: `cargo package` can fully
    /// verify them today using only crates.io.
    registry_ready: BTreeSet<String>,
    packages: BTreeMap<String, WorkspacePackage>,
}

impl Plan {
    fn patch_deps(&self, name: &str) -> &[(String, PathBuf)] {
        self.packages
            .get(name)
            .map(|package| package.registry_deps.as_slice())
            .unwrap_or(&[])
    }
}

fn cargo() -> String {
    std::env::var("CARGO").unwrap_or_else(|_| "cargo".to_owned())
}

fn workspace_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("..")
}

fn load_metadata() -> Result<Metadata, String> {
    let output = Command::new(cargo())
        .args(["metadata", "--no-deps", "--format-version", "1"])
        .current_dir(workspace_root())
        .output()
        .map_err(|error| format!("could not run cargo metadata: {error}"))?;
    if !output.status.success() {
        return Err(format!(
            "cargo metadata failed:\n{}",
            String::from_utf8_lossy(&output.stderr)
        ));
    }
    serde_json::from_slice(&output.stdout)
        .map_err(|error| format!("could not parse cargo metadata JSON: {error}"))
}

fn canonical(path: impl AsRef<Path>) -> PathBuf {
    std::fs::canonicalize(path.as_ref()).unwrap_or_else(|_| path.as_ref().to_path_buf())
}

fn dependency_kind(dependency: &Dependency) -> DepKind {
    match dependency.kind.as_deref() {
        Some("dev") => DepKind::Dev,
        Some("build") => DepKind::Build,
        _ => DepKind::Normal,
    }
}

fn build_plan() -> Result<Plan, Vec<String>> {
    let metadata = load_metadata().map_err(|error| vec![error])?;
    let members: BTreeSet<&str> = metadata
        .workspace_members
        .iter()
        .map(String::as_str)
        .collect();

    let mut packages: BTreeMap<String, WorkspacePackage> = BTreeMap::new();
    let mut dir_index: BTreeMap<PathBuf, String> = BTreeMap::new();
    for package in metadata
        .packages
        .iter()
        .filter(|package| members.contains(package.id.as_str()))
    {
        let dir = canonical(
            package
                .manifest_path
                .parent()
                .ok_or_else(|| vec![format!("{} has no manifest directory", package.name)])?,
        );
        let publishable = package
            .publish
            .as_ref()
            .is_none_or(|registries| !registries.is_empty());
        dir_index.insert(dir, package.name.clone());
        packages.insert(
            package.name.clone(),
            WorkspacePackage {
                version: package.version.clone(),
                publishable,
                registry_deps: Vec::new(),
                dependencies: BTreeSet::new(),
            },
        );
    }

    let mut issues = Vec::new();
    let mut edges: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for package in metadata
        .packages
        .iter()
        .filter(|package| members.contains(package.id.as_str()))
    {
        let Some(owner) = packages.get(&package.name) else {
            continue;
        };
        if !owner.publishable {
            continue;
        }
        for dependency in &package.dependencies {
            let Some(path) = dependency.path.as_deref() else {
                continue;
            };
            let target_dir = canonical(path);
            let Some(target_name) = dir_index.get(&target_dir) else {
                continue;
            };
            if target_name == &package.name {
                if dependency_kind(dependency) == DepKind::Dev && dependency.req != "*" {
                    issues.push(format!(
                        "{}: dev-dependency on the package itself must not carry a version; \
                         Cargo cannot resolve it before the first publish. Drop the version so \
                         the packaged manifest strips it.",
                        package.name
                    ));
                }
                continue;
            }
            let Some(target) = packages.get(target_name) else {
                continue;
            };
            let versioned = dependency.req != "*";
            match dependency_kind(dependency) {
                DepKind::Normal | DepKind::Build => {
                    if !versioned {
                        issues.push(format!(
                            "{}: {} dependency on workspace crate {} has no version; a published \
                             crate must resolve it from the registry",
                            package.name,
                            if dependency_kind(dependency) == DepKind::Build {
                                "build"
                            } else {
                                "normal"
                            },
                            target_name
                        ));
                    }
                    if !target.publishable {
                        issues.push(format!(
                            "{}: {} dependency on non-publishable workspace crate {} cannot be \
                             published",
                            package.name,
                            if dependency_kind(dependency) == DepKind::Build {
                                "build"
                            } else {
                                "normal"
                            },
                            target_name
                        ));
                    }
                    if versioned {
                        push_edge(
                            &mut edges,
                            &mut packages,
                            &package.name,
                            target_name,
                            target_dir.clone(),
                        );
                    }
                }
                DepKind::Dev => {
                    if versioned && !target.publishable {
                        issues.push(format!(
                            "{}: dev-dependency on non-publishable workspace crate {} carries a \
                             version; Cargo cannot resolve it from the registry. Drop the version \
                             so the packaged manifest strips it.",
                            package.name, target_name
                        ));
                    }
                    if versioned && target.publishable {
                        push_edge(
                            &mut edges,
                            &mut packages,
                            &package.name,
                            target_name,
                            target_dir,
                        );
                    }
                    // A versionless dev-dependency is stripped when packaging, so it
                    // neither constrains publication order nor needs a staging patch.
                }
            }
        }
    }
    if !issues.is_empty() {
        return Err(issues);
    }

    let publishable: Vec<String> = packages
        .iter()
        .filter(|(_, package)| package.publishable)
        .map(|(name, _)| name.clone())
        .collect();
    let order = topological_order(&publishable, &edges)?;
    let registry_ready = publishable
        .iter()
        .filter(|name| {
            packages
                .get(*name)
                .is_some_and(|package| package.registry_deps.is_empty())
        })
        .cloned()
        .collect();
    Ok(Plan {
        order,
        registry_ready,
        packages,
    })
}

fn push_edge(
    edges: &mut BTreeMap<String, BTreeSet<String>>,
    packages: &mut BTreeMap<String, WorkspacePackage>,
    from: &str,
    target_name: &str,
    target_dir: PathBuf,
) {
    edges
        .entry(from.to_owned())
        .or_default()
        .insert(target_name.to_owned());
    if let Some(owner) = packages.get_mut(from) {
        owner.dependencies.insert(target_name.to_owned());
        if !owner
            .registry_deps
            .iter()
            .any(|(name, _)| name == target_name)
        {
            owner
                .registry_deps
                .push((target_name.to_owned(), target_dir));
        }
    }
}

/// Kahn's algorithm with a deterministic (lexicographic) tie-break.
fn topological_order(
    nodes: &[String],
    edges: &BTreeMap<String, BTreeSet<String>>,
) -> Result<Vec<String>, Vec<String>> {
    let mut indegree: BTreeMap<&str, usize> = nodes.iter().map(|name| (name.as_str(), 0)).collect();
    let mut dependents: BTreeMap<&str, BTreeSet<&str>> = BTreeMap::new();
    for (owner, dependencies) in edges {
        for dependency in dependencies {
            if !indegree.contains_key(owner.as_str()) || !indegree.contains_key(dependency.as_str())
            {
                continue;
            }
            if let Some(degree) = indegree.get_mut(owner.as_str()) {
                *degree += 1;
            }
            dependents
                .entry(dependency.as_str())
                .or_default()
                .insert(owner.as_str());
        }
    }
    let mut ready: BTreeSet<&str> = indegree
        .iter()
        .filter(|(_, degree)| **degree == 0)
        .map(|(name, _)| *name)
        .collect();
    let mut order = Vec::with_capacity(nodes.len());
    while let Some(next) = ready.iter().next().copied() {
        ready.remove(next);
        order.push(next.to_owned());
        for dependent in dependents.get(next).cloned().unwrap_or_default() {
            if let Some(degree) = indegree.get_mut(dependent) {
                *degree -= 1;
                if *degree == 0 {
                    ready.insert(dependent);
                }
            }
        }
    }
    if order.len() != nodes.len() {
        let stuck = nodes
            .iter()
            .filter(|name| !order.contains(name))
            .cloned()
            .collect::<Vec<_>>();
        return Err(vec![format!(
            "workspace dependency cycle among publishable crates: {}",
            stuck.join(", ")
        )]);
    }
    Ok(order)
}

fn print_order(plan: &Plan) {
    println!(
        "leaf-first publish order ({} publishable crates; {} registry-ready leaves):",
        plan.order.len(),
        plan.registry_ready.len()
    );
    for (position, name) in plan.order.iter().enumerate() {
        let package = plan.packages.get(name);
        let mode = if plan.registry_ready.contains(name) {
            "full verify"
        } else {
            "staged no-verify"
        };
        let deps = package
            .map(|package| {
                package
                    .dependencies
                    .iter()
                    .cloned()
                    .collect::<Vec<_>>()
                    .join(", ")
            })
            .unwrap_or_default();
        println!(
            "{:>3}. {:<28} [{mode}] deps: [{}]",
            position + 1,
            name,
            deps
        );
    }
}

fn package_arguments(name: &str, plan: &Plan, verify: bool, allow_dirty: bool) -> Command {
    let mut command = Command::new(cargo());
    command.current_dir(workspace_root());
    command.arg("package").arg("-p").arg(name);
    if !verify {
        command.arg("--no-verify");
    }
    if allow_dirty {
        command.arg("--allow-dirty");
    }
    // Before the first release none of the reyin crates are on crates.io, so a
    // packaged manifest that keeps a versioned workspace dependency cannot be
    // resolved without redirecting that dependency to its workspace path. Leaf
    // crates have no such dependencies, so they are verified standalone.
    for (dependency, directory) in plan.patch_deps(name) {
        command.arg("--config").arg(format!(
            "patch.crates-io.{dependency}.path={:?}",
            directory.display().to_string()
        ));
    }
    command.env("REYIN_PDFIUM_OFFLINE", "1");
    command
}

fn crate_contents(name: &str, allow_dirty: bool) -> Result<Vec<String>, String> {
    let mut command = Command::new(cargo());
    command.args(["package", "-p", name, "--list"]);
    if allow_dirty {
        command.arg("--allow-dirty");
    }
    let output = command
        .current_dir(workspace_root())
        .output()
        .map_err(|error| format!("could not list the {name} package: {error}"))?;
    if !output.status.success() {
        return Err(format!(
            "could not list the {name} package:\n{}",
            String::from_utf8_lossy(&output.stderr)
        ));
    }
    Ok(String::from_utf8_lossy(&output.stdout)
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(str::to_owned)
        .collect())
}

fn check_crate_contents(name: &str, files: &[String]) -> Result<(), String> {
    const FORBIDDEN: [&str; 6] = ["target/", ".git/", ".env", "id_rsa", ".pem", ".key"];
    for file in files {
        if file.starts_with('/') || file.contains("..") {
            return Err(format!("{name}: package contains an unsafe path: {file}"));
        }
        if let Some(pattern) = FORBIDDEN
            .iter()
            .find(|pattern| file.contains(**pattern) || file.starts_with(**pattern))
        {
            return Err(format!(
                "{name}: package contains a forbidden entry ({pattern}): {file}"
            ));
        }
    }
    if !files.iter().any(|file| file == "Cargo.toml") {
        return Err(format!("{name}: package does not contain Cargo.toml"));
    }
    Ok(())
}

/// Data payload a release must ship inside a crate, checked against
/// `cargo package --list` after packaging.
struct ExpectedPayload {
    /// Directory prefix and the exact number of entries that must be under it.
    directory: Option<(&'static str, usize)>,
    /// Files that must be present, relative to the package root.
    files: &'static [&'static str],
}

/// Expected data payloads for crates whose value is their embedded data.
///
/// Extend this table when a crate's `.crate` must ship data that compiling the
/// library alone would not prove.
fn expected_payload(name: &str) -> Option<ExpectedPayload> {
    match name {
        "reyin-profiles" => Some(ExpectedPayload {
            directory: Some(("profiles/", 17)),
            files: &[
                "profiles/ble-services.toml",
                "profiles/media/catalog.json",
                "profiles/devices/lab/zebra-zd421-203.toml",
            ],
        }),
        "reyin-render" => Some(ExpectedPayload {
            directory: None,
            files: &[
                "fonts/Inter.ttf",
                "fonts/NotoSansArabic.ttf",
                "fonts/NotoSansCJK-Subset.ttf",
                "fonts/NotoSansMono.ttf",
            ],
        }),
        _ => None,
    }
}

fn check_expected_payload(name: &str, files: &[String]) -> Result<(), String> {
    let Some(expected) = expected_payload(name) else {
        return Ok(());
    };
    if let Some((prefix, expected_count)) = expected.directory {
        let actual = files.iter().filter(|file| file.starts_with(prefix)).count();
        if actual != expected_count {
            return Err(format!(
                "{name}: expected {expected_count} entries under {prefix}, found {actual}"
            ));
        }
    }
    for required in expected.files {
        if !files.iter().any(|file| file.as_str() == *required) {
            return Err(format!(
                "{name}: required data payload file is missing: {required}"
            ));
        }
    }
    Ok(())
}

fn check_crate_size(name: &str, version: &str) -> Result<u64, String> {
    let path = workspace_root()
        .join("target/package")
        .join(format!("{name}-{version}.crate"));
    let size = std::fs::metadata(&path)
        .map_err(|error| format!("{name}: missing {}: {error}", path.display()))?
        .len();
    if size > CRATES_IO_MAX_CRATE_BYTES {
        return Err(format!(
            "{name}: {} is {size} bytes, above the crates.io 10 MiB limit",
            path.display()
        ));
    }
    Ok(size)
}

fn package_check(options: &[String]) -> ExitCode {
    let force_no_verify = options.iter().any(|option| option == "--no-verify");
    let verify_all = options.iter().any(|option| option == "--verify-all");
    let allow_dirty = options.iter().any(|option| option == "--allow-dirty");
    let plan = match build_plan() {
        Ok(plan) => plan,
        Err(issues) => {
            for issue in issues {
                eprintln!("error: {issue}");
            }
            return ExitCode::FAILURE;
        }
    };
    print_order(&plan);
    println!();

    let mut files_by_crate: Vec<(String, Vec<String>)> = Vec::new();
    let mut full_verified = 0_usize;
    let mut staged = 0_usize;
    for (position, name) in plan.order.iter().enumerate() {
        let verify = if force_no_verify {
            false
        } else {
            verify_all || plan.registry_ready.contains(name)
        };
        println!(
            "[{}/{}] cargo package -p {name} ({})",
            position + 1,
            plan.order.len(),
            if verify {
                "full verification"
            } else {
                "staged --no-verify"
            }
        );
        let status = package_arguments(name, &plan, verify, allow_dirty)
            .status()
            .map_err(|error| format!("could not run cargo package for {name}: {error}"));
        match status {
            Ok(status) if status.success() => {}
            Ok(status) => {
                eprintln!();
                eprintln!(
                    "error: cargo package failed for {name} ({status}); stopping at the first broken crate"
                );
                return ExitCode::FAILURE;
            }
            Err(error) => {
                eprintln!();
                eprintln!("error: {error}");
                return ExitCode::FAILURE;
            }
        }
        if verify {
            full_verified += 1;
        } else {
            staged += 1;
        }
        match crate_contents(name, allow_dirty) {
            Ok(files) => files_by_crate.push((name.clone(), files)),
            Err(error) => {
                eprintln!("error: {error}");
                return ExitCode::FAILURE;
            }
        }
    }

    println!();
    println!("package content checks:");
    let mut total = 0_u64;
    for (name, files) in &files_by_crate {
        if let Err(error) = check_crate_contents(name, files) {
            eprintln!("error: {error}");
            return ExitCode::FAILURE;
        }
        if let Err(error) = check_expected_payload(name, files) {
            eprintln!("error: {error}");
            return ExitCode::FAILURE;
        }
        let Some(package) = plan.packages.get(name) else {
            eprintln!("error: {name} missing from the plan");
            return ExitCode::FAILURE;
        };
        match check_crate_size(name, &package.version) {
            Ok(size) => {
                total += size;
                println!("  {name}: {} files, {} bytes", files.len(), size);
            }
            Err(error) => {
                eprintln!("error: {error}");
                return ExitCode::FAILURE;
            }
        }
    }
    println!(
        "ok: {} crates packaged in leaf-first order ({full_verified} full-verified, \
         {staged} staged no-verify); {total} bytes of .crate files",
        files_by_crate.len()
    );
    ExitCode::SUCCESS
}

fn publish_order() -> ExitCode {
    match build_plan() {
        Ok(plan) => {
            print_order(&plan);
            ExitCode::SUCCESS
        }
        Err(issues) => {
            for issue in issues {
                eprintln!("error: {issue}");
            }
            ExitCode::FAILURE
        }
    }
}

pub(crate) fn run(command: &str, options: &[String]) -> ExitCode {
    match command {
        "publish-order" => publish_order(),
        "package-check" => package_check(options),
        _ => ExitCode::FAILURE,
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;

    fn names(values: &[&str]) -> Vec<String> {
        values.iter().map(|value| (*value).to_owned()).collect()
    }

    #[test]
    fn topological_order_is_leaf_first_and_deterministic() {
        let nodes = names(&["a", "b", "c", "d"]);
        let mut edges = BTreeMap::new();
        edges.insert("b".to_owned(), BTreeSet::from(["a".to_owned()]));
        edges.insert("c".to_owned(), BTreeSet::from(["a".to_owned()]));
        edges.insert(
            "d".to_owned(),
            BTreeSet::from(["b".to_owned(), "c".to_owned()]),
        );
        let order = topological_order(&nodes, &edges).unwrap();
        assert_eq!(order, names(&["a", "b", "c", "d"]));
    }

    #[test]
    fn expected_payloads_detect_missing_data() {
        let mut profiles = vec![
            "profiles/ble-services.toml".to_owned(),
            "profiles/media/catalog.json".to_owned(),
            "profiles/devices/lab/zebra-zd421-203.toml".to_owned(),
        ];
        for index in 0..14 {
            profiles.push(format!("profiles/devices/generic/generic-{index}.toml"));
        }
        assert_eq!(profiles.len(), 17);
        assert!(check_expected_payload("reyin-profiles", &profiles).is_ok());
        assert!(check_expected_payload("reyin-profiles", &profiles[..profiles.len() - 1]).is_err());
        let without_ble = profiles
            .iter()
            .filter(|file| file.as_str() != "profiles/ble-services.toml")
            .cloned()
            .collect::<Vec<_>>();
        assert!(check_expected_payload("reyin-profiles", &without_ble).is_err());

        let render = names(&[
            "fonts/Inter.ttf",
            "fonts/NotoSansArabic.ttf",
            "fonts/NotoSansCJK-Subset.ttf",
            "fonts/NotoSansMono.ttf",
        ]);
        assert!(check_expected_payload("reyin-render", &render).is_ok());
        assert!(check_expected_payload("reyin-render", &render[..3]).is_err());
        assert!(check_expected_payload("reyin-core", &[]).is_ok());
    }

    #[test]
    fn topological_order_reports_cycles() {
        let nodes = names(&["a", "b"]);
        let mut edges = BTreeMap::new();
        edges.insert("a".to_owned(), BTreeSet::from(["b".to_owned()]));
        edges.insert("b".to_owned(), BTreeSet::from(["a".to_owned()]));
        let error = topological_order(&nodes, &edges).unwrap_err();
        assert!(error[0].contains("cycle"), "{error:?}");
    }
}
