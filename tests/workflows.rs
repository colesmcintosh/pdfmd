//! Guard the GitHub Actions supply-chain policy: SHA pins, Dependabot
//! coverage for Action pins, the fuzz crate, and the Python build-system,
//! and least-privilege workflow tokens.

use std::fs;
use std::path::{Path, PathBuf};
#[cfg(unix)]
use std::process::Command;

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn workflow_files() -> Vec<PathBuf> {
    let dir = repo_root().join(".github/workflows");
    let mut files: Vec<PathBuf> = fs::read_dir(&dir)
        .unwrap_or_else(|e| panic!("read {}: {e}", dir.display()))
        .map(|entry| entry.expect("workflow dir entry").path())
        .filter(|path| {
            matches!(
                path.extension().and_then(|ext| ext.to_str()),
                Some("yml" | "yaml")
            )
        })
        .collect();
    files.sort();
    assert!(
        !files.is_empty(),
        "expected workflow files in {}",
        dir.display()
    );
    files
}

fn read(path: &Path) -> String {
    fs::read_to_string(path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()))
}

fn uses_spec(line: &str) -> Option<&str> {
    let trimmed = line.trim();
    if trimmed.starts_with('#') {
        return None;
    }
    let trimmed = trimmed.strip_prefix("- ").unwrap_or(trimmed);
    trimmed.strip_prefix("uses:").map(str::trim)
}

fn split_pin_comment(spec: &str) -> (&str, Option<&str>) {
    match spec.split_once(" # ") {
        Some((pin, comment)) => (pin.trim(), Some(comment.trim())),
        None => (spec, None),
    }
}

fn is_full_commit_sha(rev: &str) -> bool {
    rev.len() == 40 && rev.bytes().all(|b| b.is_ascii_hexdigit())
}

fn is_sha256_digest(digest: &str) -> bool {
    digest.len() == 64 && digest.bytes().all(|b| b.is_ascii_hexdigit())
}

fn third_party_pin_ok(pin: &str) -> bool {
    if pin.starts_with("./") {
        return true;
    }
    if let Some(image) = pin.strip_prefix("docker://") {
        return image
            .rsplit_once("@sha256:")
            .is_some_and(|(_, digest)| is_sha256_digest(digest));
    }
    pin.rsplit_once('@')
        .is_some_and(|(name, rev)| name.contains('/') && is_full_commit_sha(rev))
}

fn version_comment_ok(comment: &str) -> bool {
    let Some(rest) = comment.strip_prefix('v') else {
        return false;
    };
    let mut parts = rest.split('.');
    let (Some(major), Some(minor), Some(patch)) = (parts.next(), parts.next(), parts.next()) else {
        return false;
    };
    parts.next().is_none()
        && [major, minor, patch]
            .iter()
            .all(|part| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit()))
}

fn top_level_permissions(text: &str) -> Option<Vec<String>> {
    let mut lines = text.lines();
    while let Some(line) = lines.next() {
        if line == "permissions:" {
            let mut entries = Vec::new();
            for next in lines {
                if next.trim().is_empty() || next.trim_start().starts_with('#') {
                    continue;
                }
                if !next.starts_with(' ') && !next.starts_with('\t') {
                    break;
                }
                entries.push(permission_entry(next));
            }
            return Some(entries);
        }
        if let Some(rest) = line.strip_prefix("permissions:") {
            let rest = rest.trim();
            if !rest.is_empty() {
                return Some(vec![format!("inline:{rest}")]);
            }
        }
    }
    None
}

fn job_blocks(text: &str) -> Vec<(String, String)> {
    let mut jobs = Vec::new();
    let mut in_jobs = false;
    let mut current_name: Option<String> = None;
    let mut current_body = String::new();

    for line in text.lines() {
        if !in_jobs {
            if line == "jobs:" {
                in_jobs = true;
            }
            continue;
        }
        if !line.is_empty() && !line.starts_with(' ') && !line.starts_with('\t') {
            break;
        }
        if let Some(name) = line.strip_prefix("  ") {
            if !name.starts_with(' ') && name.ends_with(':') && !name.starts_with('#') {
                if let Some(prev) = current_name.take() {
                    jobs.push((prev, std::mem::take(&mut current_body)));
                }
                current_name = Some(name.trim_end_matches(':').to_string());
                continue;
            }
        }
        if current_name.is_some() {
            current_body.push_str(line);
            current_body.push('\n');
        }
    }
    if let Some(prev) = current_name {
        jobs.push((prev, current_body));
    }
    jobs
}

fn job_permission_entries(job_body: &str) -> Option<Vec<String>> {
    let mut lines = job_body.lines();
    while let Some(line) = lines.next() {
        if line.trim() == "permissions:" && line.starts_with("    ") {
            let mut entries = Vec::new();
            for next in lines {
                if next.trim().is_empty() || next.trim_start().starts_with('#') {
                    continue;
                }
                if next.starts_with("    ") && !next.starts_with("      ") {
                    break;
                }
                if !next.starts_with(' ') {
                    break;
                }
                entries.push(permission_entry(next));
            }
            return Some(entries);
        }
    }
    None
}

fn permission_entry(line: &str) -> String {
    line.trim()
        .split(" # ")
        .next()
        .unwrap_or("")
        .trim()
        .to_string()
}

fn ci_jobs() -> Vec<(String, String)> {
    job_blocks(&read(&repo_root().join(".github/workflows/ci.yml")))
}

fn job_body<'a>(jobs: &'a [(String, String)], name: &str) -> &'a str {
    jobs.iter()
        .find(|(n, _)| n == name)
        .map(|(_, body)| body.as_str())
        .unwrap_or_else(|| panic!("ci.yml: missing `{name}` job"))
}

fn job_display_name(job_body: &str) -> &str {
    for line in job_body.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix("name:") {
            return rest.trim();
        }
    }
    panic!("job body has no `name:`");
}

fn env_value(job_body: &str, key: &str) -> String {
    let prefix = format!("{key}:");
    for line in job_body.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix(&prefix) {
            return rest.trim().trim_matches('"').to_string();
        }
    }
    panic!("job body has no `{key}`");
}

fn pinned_release_version(job_body: &str, key: &str) -> String {
    let version = env_value(job_body, key);
    let mut parts = version.split('.');
    let (Some(major), Some(minor), Some(patch)) = (parts.next(), parts.next(), parts.next()) else {
        panic!("{key} must be X.Y.Z, got {version}");
    };
    assert!(
        parts.next().is_none()
            && [major, minor, patch]
                .iter()
                .all(|part| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit())),
        "{key} must be X.Y.Z, got {version}"
    );
    version
}

struct DependabotUpdate {
    ecosystem: String,
    directory: String,
    interval: Option<String>,
    has_groups: bool,
}

fn yaml_scalar(value: &str) -> String {
    let value = match value.split_once(" #") {
        Some((before, _)) => before.trim(),
        None => value.trim(),
    };
    if value.len() >= 2
        && ((value.starts_with('"') && value.ends_with('"'))
            || (value.starts_with('\'') && value.ends_with('\'')))
    {
        value[1..value.len() - 1].to_string()
    } else {
        value.to_string()
    }
}

fn dependabot_updates(text: &str) -> Vec<DependabotUpdate> {
    let mut updates = Vec::new();
    let mut current: Option<DependabotUpdate> = None;

    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        if let Some(rest) = trimmed.strip_prefix("- package-ecosystem:") {
            if let Some(prev) = current.take() {
                updates.push(prev);
            }
            current = Some(DependabotUpdate {
                ecosystem: yaml_scalar(rest),
                directory: String::new(),
                interval: None,
                has_groups: false,
            });
            continue;
        }
        let Some(entry) = current.as_mut() else {
            continue;
        };
        if let Some(rest) = trimmed.strip_prefix("directory:") {
            entry.directory = yaml_scalar(rest);
        } else if let Some(rest) = trimmed.strip_prefix("interval:") {
            entry.interval = Some(yaml_scalar(rest));
        } else if trimmed.starts_with("groups:") {
            entry.has_groups = true;
        }
    }
    if let Some(prev) = current {
        updates.push(prev);
    }
    updates
}

fn dependabot_dir(root: &Path, directory: &str) -> PathBuf {
    if directory == "/" {
        root.to_path_buf()
    } else {
        root.join(directory.trim_start_matches('/'))
    }
}

#[test]
fn third_party_actions_are_pinned_to_full_commit_shas() {
    for path in workflow_files() {
        let text = read(&path);
        let mut saw_uses = false;
        for (idx, line) in text.lines().enumerate() {
            let Some(spec) = uses_spec(line) else {
                continue;
            };
            saw_uses = true;
            let (pin, comment) = split_pin_comment(spec);
            assert!(
                third_party_pin_ok(pin),
                "{}:{}: `{pin}` must be a full commit SHA (or a local/docker digest pin)",
                path.display(),
                idx + 1
            );
            if pin.starts_with("./") {
                continue;
            }
            let comment = comment.unwrap_or("");
            assert!(
                version_comment_ok(comment),
                "{}:{}: `{pin}` needs a trailing `# vX.Y.Z` comment, got `{comment}`",
                path.display(),
                idx + 1
            );
        }
        assert!(
            saw_uses,
            "{}: expected at least one `uses:` step",
            path.display()
        );
    }
}

#[test]
fn workflows_default_to_contents_read() {
    for path in workflow_files() {
        let text = read(&path);
        let entries = top_level_permissions(&text).unwrap_or_else(|| {
            panic!("{}: missing top-level `permissions:` block", path.display())
        });
        assert_eq!(
            entries,
            ["contents: read"],
            "{}: top-level permissions must be exactly `contents: read`",
            path.display()
        );
    }
}

#[test]
fn extra_token_scopes_are_granted_per_job() {
    for path in workflow_files() {
        let text = read(&path);
        let file = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
        for (job, body) in job_blocks(&text) {
            let Some(entries) = job_permission_entries(&body) else {
                continue;
            };
            let writes_contents = entries.iter().any(|e| e == "contents: write");
            if writes_contents {
                assert_eq!(
                    (file, job.as_str()),
                    ("release.yml", "release"),
                    "{} job `{job}`: `contents: write` is only for the GitHub release upload",
                    path.display()
                );
            }
            for entry in &entries {
                let allowed = matches!(
                    entry.as_str(),
                    "contents: read"
                        | "contents: write"
                        | "pages: write"
                        | "id-token: write"
                        | "actions: read"
                );
                assert!(
                    allowed,
                    "{} job `{job}`: unexpected permission `{entry}`",
                    path.display()
                );
            }
        }
    }
}

#[test]
fn release_publish_job_stays_read_only() {
    let path = repo_root().join(".github/workflows/release.yml");
    let text = read(&path);
    let jobs = job_blocks(&text);
    let publish = jobs
        .iter()
        .find(|(name, _)| name == "publish")
        .unwrap_or_else(|| panic!("{}: missing publish job", path.display()));
    assert!(
        job_permission_entries(&publish.1).is_none(),
        "{}: crates.io publish must inherit top-level `contents: read`",
        path.display()
    );
    assert!(
        publish.1.contains("secrets.CARGO_REGISTRY_TOKEN"),
        "{}: publish job must keep reading CARGO_REGISTRY_TOKEN from secrets",
        path.display()
    );

    let release = jobs
        .iter()
        .find(|(name, _)| name == "release")
        .unwrap_or_else(|| panic!("{}: missing release job", path.display()));
    let entries = job_permission_entries(&release.1).unwrap_or_else(|| {
        panic!(
            "{}: release job needs job-level permissions",
            path.display()
        )
    });
    assert!(
        entries.iter().any(|e| e == "contents: write"),
        "{}: release job needs `contents: write` to upload archives",
        path.display()
    );
    assert!(
        text.contains("zizmor: ignore[use-trusted-publishing]"),
        "{}: cargo publish keeps CARGO_REGISTRY_TOKEN and must document that for zizmor",
        path.display()
    );
}

#[test]
fn dependabot_update_parser_reads_ecosystem_directory_and_groups() {
    let text = "\
version: 2
updates:
  - package-ecosystem: github-actions
    directory: /
    schedule:
      interval: weekly
  - package-ecosystem: cargo
    directory: /fuzz
    schedule:
      interval: weekly
    groups:
      fuzz:
        patterns:
          - \"*\"
";
    let updates = dependabot_updates(text);
    assert_eq!(updates.len(), 2);
    assert_eq!(updates[0].ecosystem, "github-actions");
    assert_eq!(updates[0].directory, "/");
    assert_eq!(updates[0].interval.as_deref(), Some("weekly"));
    assert!(!updates[0].has_groups);
    assert_eq!(updates[1].ecosystem, "cargo");
    assert_eq!(updates[1].directory, "/fuzz");
    assert!(updates[1].has_groups);
}

#[test]
fn dependabot_covers_actions_fuzz_and_python() {
    let root = repo_root();
    let path = root.join(".github/dependabot.yml");
    let text = read(&path);
    let updates = dependabot_updates(&text);
    assert!(
        !updates.is_empty(),
        "{}: expected at least one Dependabot update entry",
        path.display()
    );

    for update in &updates {
        assert!(
            !update.ecosystem.is_empty() && !update.directory.is_empty(),
            "{}: each update needs package-ecosystem and directory, got `{}` at `{}`",
            path.display(),
            update.ecosystem,
            update.directory
        );
        let dir = dependabot_dir(&root, &update.directory);
        assert!(
            dir.is_dir(),
            "{}: directory `{}` for `{}` does not exist at {}",
            path.display(),
            update.directory,
            update.ecosystem,
            dir.display()
        );
        match update.ecosystem.as_str() {
            "github-actions" => assert!(
                dir.join(".github/workflows").is_dir(),
                "{}: github-actions at `{}` must see workflow files",
                path.display(),
                update.directory
            ),
            "cargo" => assert!(
                dir.join("Cargo.toml").is_file(),
                "{}: cargo at `{}` must point at a Cargo.toml",
                path.display(),
                update.directory
            ),
            "pip" => assert!(
                dir.join("pyproject.toml").is_file(),
                "{}: pip at `{}` must point at a pyproject.toml",
                path.display(),
                update.directory
            ),
            _ => {}
        }
    }

    let required = [
        ("github-actions", "/"),
        ("cargo", "/fuzz"),
        ("pip", "/python"),
    ];
    for (ecosystem, directory) in required {
        let update = updates
            .iter()
            .find(|u| u.ecosystem == ecosystem && u.directory == directory)
            .unwrap_or_else(|| {
                panic!(
                    "{}: Dependabot must watch `{ecosystem}` at `{directory}`",
                    path.display()
                )
            });
        assert_eq!(
            update.interval.as_deref(),
            Some("weekly"),
            "{}: `{ecosystem}` at `{directory}` must stay on a weekly schedule",
            path.display()
        );
        assert!(
            update.has_groups,
            "{}: `{ecosystem}` at `{directory}` must group updates",
            path.display()
        );
    }

    assert!(
        updates
            .iter()
            .all(|u| !(u.ecosystem == "cargo" && u.directory == "/")),
        "{}: root cargo is not useful — `[dependencies]` is empty",
        path.display()
    );
    assert!(
        text.contains("cooldown:") && text.contains("default-days: 7"),
        "{}: github-actions updates need a Dependabot cooldown of at least 7 days",
        path.display()
    );
}

#[test]
fn contributing_documents_the_pinning_policy() {
    let path = repo_root().join("CONTRIBUTING.md");
    let text = read(&path);
    assert!(
        text.contains("full commit SHA") && text.contains("# vX.Y.Z"),
        "{}: document that Actions are pinned to a full commit SHA with a `# vX.Y.Z` comment",
        path.display()
    );
    assert!(
        text.contains("/fuzz") && text.contains("/python"),
        "{}: document Dependabot cargo `/fuzz` and pip `/python` coverage",
        path.display()
    );
}

#[test]
fn python_ci_covers_macos_and_windows_without_renaming_ubuntu_checks() {
    let path = repo_root().join(".github/workflows/ci.yml");
    let text = read(&path);
    let jobs = job_blocks(&text);
    let python = jobs
        .iter()
        .find(|(name, _)| name == "python")
        .unwrap_or_else(|| panic!("{}: missing python job", path.display()));
    let test = jobs
        .iter()
        .find(|(name, _)| name == "test")
        .unwrap_or_else(|| panic!("{}: missing test job", path.display()));
    let body = &python.1;

    assert!(
        body.contains("runs-on: ${{ matrix.os }}"),
        "{}: python job must run on matrix.os so macOS/Windows wheels get tested",
        path.display()
    );

    let os_matrix = "os: ${{ github.event_name == 'pull_request' && fromJSON('[\"ubuntu-latest\"]') || fromJSON('[\"ubuntu-latest\",\"macos-latest\",\"windows-latest\"]') }}";
    assert!(
        test.1.contains(os_matrix),
        "{}: test job OS matrix changed; keep the python job in sync",
        path.display()
    );
    assert!(
        body.contains(os_matrix),
        "{}: python job must use the same PR vs main OS matrix as the test job",
        path.display()
    );

    // Branch protection requires `python (3.11)` and `python (3.13)` on Ubuntu.
    // Other OS entries must not reuse those names.
    assert!(
        body.contains("format('python ({0})', matrix.python)")
            && body.contains("format('python ({0}, {1})', matrix.python, matrix.os)"),
        "{}: Ubuntu python checks must stay `python (3.11)` / `python (3.13)`; other OSes need a distinct name",
        path.display()
    );

    assert!(
        body.contains("pdfmd.dll") && body.contains("libpdfmd.dylib"),
        "{}: wheel build must pass the platform cdylib, not only libpdfmd.so",
        path.display()
    );
    assert!(
        !body.contains("head -1"),
        "{}: CLI smoke must not call `head`; it is missing from Windows PowerShell",
        path.display()
    );
}

#[test]
fn fuzz_workflow_runs_listed_targets_on_a_schedule() {
    let path = repo_root().join(".github/workflows/fuzz.yml");
    let text = read(&path);
    assert!(
        text.contains("cron:") && text.contains("workflow_dispatch:"),
        "{}: must run on a weekly cron and workflow_dispatch",
        path.display()
    );
    assert!(
        text.contains("rustup toolchain install nightly"),
        "{}: must install nightly",
        path.display()
    );
    assert!(
        text.contains("CARGO_FUZZ_VERSION:") && text.contains("cargo install cargo-fuzz --version"),
        "{}: must pin cargo-fuzz with --version",
        path.display()
    );
    assert!(
        text.contains("cargo fuzz list") || text.contains("cargo +nightly fuzz list"),
        "{}: must enumerate targets with `cargo fuzz list`",
        path.display()
    );
    assert!(
        text.contains("-max_total_time="),
        "{}: each target needs a bounded libFuzzer time",
        path.display()
    );
    assert!(
        text.contains("timeout-minutes:"),
        "{}: the job needs a GitHub timeout",
        path.display()
    );
    assert!(
        text.contains("if: failure()") && text.contains("upload-artifact"),
        "{}: must upload fuzz/artifacts on failure",
        path.display()
    );
    assert!(
        text.contains("path: fuzz/artifacts/") || text.contains("path: fuzz/artifacts"),
        "{}: uploaded path must be the cargo-fuzz artifact directory",
        path.display()
    );

    let jobs = job_blocks(&text);
    let fuzz = jobs
        .iter()
        .find(|(name, _)| name == "fuzz")
        .unwrap_or_else(|| panic!("{}: missing fuzz job", path.display()));
    assert!(
        job_permission_entries(&fuzz.1).is_none(),
        "{}: fuzz job must inherit top-level `contents: read`",
        path.display()
    );

    let contributing = read(&repo_root().join("CONTRIBUTING.md"));
    assert!(
        contributing.contains("fuzz.yml") && contributing.contains("fuzz-artifacts"),
        "CONTRIBUTING.md: document how to reproduce a CI crash from the fuzz-artifacts upload"
    );
}

#[test]
fn required_ci_check_names_are_unchanged() {
    // Branch protection matches these `name:` values exactly. Renaming
    // a job silently drops it from the merge gate.
    let jobs = ci_jobs();
    assert_eq!(job_display_name(job_body(&jobs, "lint")), "lint");
    assert_eq!(
        job_display_name(job_body(&jobs, "test")),
        "test (${{ matrix.os }})"
    );
    let python_name = job_display_name(job_body(&jobs, "python"));
    assert!(
        python_name.contains("format('python ({0})', matrix.python)")
            && python_name.contains("format('python ({0}, {1})', matrix.python, matrix.os)"),
        "ubuntu python checks must stay `python (3.11)` / `python (3.13)`; other OSes need a distinct name, got {python_name}"
    );
    let python = job_body(&jobs, "python");
    assert!(
        python.contains("\"3.11\"") && python.contains("\"3.13\""),
        "python matrix must keep 3.11 and 3.13"
    );
}

#[test]
fn ci_jobs_have_timeouts() {
    for (name, body) in ci_jobs() {
        assert!(
            body.lines()
                .any(|line| line.trim().starts_with("timeout-minutes:")),
            "ci.yml job `{name}` needs timeout-minutes"
        );
    }
}

#[test]
fn checkouts_do_not_persist_credentials() {
    for path in workflow_files() {
        let text = read(&path);
        let checkouts = text
            .lines()
            .filter(|line| uses_spec(line).is_some_and(|spec| spec.contains("actions/checkout@")))
            .count();
        let persist = text
            .lines()
            .filter(|line| line.trim() == "persist-credentials: false")
            .count();
        assert_eq!(
            checkouts, persist,
            "{}: every actions/checkout must set persist-credentials: false ({} checkouts, {} pins)",
            path.display(),
            checkouts,
            persist
        );
        assert!(
            checkouts > 0,
            "{}: expected at least one actions/checkout",
            path.display()
        );
    }
}

#[test]
fn actionlint_job_is_pinned_advisory_and_always_runs() {
    let jobs = ci_jobs();
    let body = job_body(&jobs, "actionlint");
    assert_eq!(job_display_name(body), "actionlint");
    assert!(
        body.lines()
            .any(|line| line.trim() == "runs-on: ubuntu-latest"),
        "actionlint must stay on ubuntu-latest"
    );
    assert!(
        body.lines().any(|line| line.trim() == "timeout-minutes: 5"),
        "actionlint needs a short timeout"
    );
    assert!(
        !body.lines().any(|line| line.trim().starts_with("if:")),
        "actionlint must run on pull_request and push to main, not behind an if:"
    );

    let actionlint_version = pinned_release_version(body, "ACTIONLINT_VERSION");
    let zizmor_version = pinned_release_version(body, "ZIZMOR_VERSION");
    let actionlint_sha = env_value(body, "ACTIONLINT_SHA256");
    let zizmor_sha = env_value(body, "ZIZMOR_SHA256");
    assert!(
        is_sha256_digest(&actionlint_sha),
        "ACTIONLINT_SHA256 must be a 64-char hex digest, got {actionlint_sha}"
    );
    assert!(
        is_sha256_digest(&zizmor_sha),
        "ZIZMOR_SHA256 must be a 64-char hex digest, got {zizmor_sha}"
    );
    assert!(
        body.contains("sha256sum -c"),
        "actionlint must verify the prebuilt archive checksums"
    );
    assert!(
        body.contains("releases/download/v${ACTIONLINT_VERSION}/")
            && body.contains("releases/download/v${ZIZMOR_VERSION}/"),
        "actionlint must download versioned GitHub releases, not latest"
    );
    assert!(
        !body.contains("/latest/"),
        "actionlint must not float on the latest GitHub release"
    );
    assert!(
        body.contains("actionlint -color") && body.contains("zizmor --no-progress ."),
        "actionlint must run both actionlint and zizmor on the repo"
    );
    assert!(
        body.contains(&format!("actionlint_{actionlint_version}_linux_amd64.tar.gz"))
            && body.contains("zizmor-x86_64-unknown-linux-gnu.tar.gz"),
        "actionlint must install the linux amd64 release archives for {actionlint_version} / {zizmor_version}"
    );

    let mut uses = Vec::new();
    for line in body.lines() {
        if let Some(spec) = uses_spec(line) {
            uses.push(spec.to_string());
        }
    }
    assert_eq!(
        uses.len(),
        1,
        "actionlint should only check out the repo, got {uses:?}"
    );
    assert!(
        uses[0].starts_with("actions/checkout@"),
        "actionlint must not add a third-party install action, got {}",
        uses[0]
    );
}

#[test]
fn semver_checks_job_is_pinned_advisory_and_pr_only() {
    let jobs = ci_jobs();
    let body = job_body(&jobs, "semver-checks");
    assert_eq!(job_display_name(body), "semver-checks");
    assert!(
        body.lines()
            .any(|line| line.trim() == "if: github.event_name == 'pull_request'"),
        "semver-checks must run only on pull_request"
    );

    let version = pinned_release_version(body, "CARGO_SEMVER_CHECKS_VERSION");
    let sha = env_value(body, "CARGO_SEMVER_CHECKS_SHA256");
    assert!(
        is_sha256_digest(&sha),
        "CARGO_SEMVER_CHECKS_SHA256 must be a 64-char hex digest, got {sha}"
    );
    assert!(
        body.contains("sha256sum -c"),
        "semver-checks must verify the prebuilt archive checksum"
    );
    assert!(
        body.contains("releases/download/v${CARGO_SEMVER_CHECKS_VERSION}/"),
        "semver-checks must download a versioned GitHub release, not latest"
    );
    assert!(
        !body.contains("/latest/"),
        "semver-checks must not float on the latest GitHub release"
    );
    assert!(
        body.contains("cargo semver-checks --default-features"),
        "semver-checks must use default features so `fuzzing` stays off"
    );
    assert!(
        !body.contains("--release-type") && !body.contains("--baseline-"),
        "semver-checks must compare to crates.io from Cargo.toml, not a forced baseline"
    );
    assert!(
        body.contains(&format!("v{version}/")) || body.contains("v${CARGO_SEMVER_CHECKS_VERSION}/"),
        "semver-checks must pin cargo-semver-checks {version}"
    );

    let mut uses = Vec::new();
    for line in body.lines() {
        if let Some(spec) = uses_spec(line) {
            uses.push(spec.to_string());
        }
    }
    assert_eq!(
        uses.len(),
        1,
        "semver-checks should only check out the repo, got {uses:?}"
    );
    assert!(
        uses[0].starts_with("actions/checkout@"),
        "semver-checks must not add a third-party install action, got {}",
        uses[0]
    );
}

#[test]
fn contributing_documents_actionlint_and_zizmor() {
    let path = repo_root().join("CONTRIBUTING.md");
    let text = read(&path);
    assert!(
        text.contains("actionlint") && text.contains("zizmor"),
        "{}: document the actionlint and zizmor job",
        path.display()
    );
    assert!(
        text.contains("ACTIONLINT_VERSION") && text.contains("ZIZMOR_VERSION"),
        "{}: document the pinned actionlint and zizmor version env vars",
        path.display()
    );
    assert!(
        text.contains("lint")
            && text.contains("test (ubuntu-latest)")
            && text.contains("python (3.11)")
            && text.contains("python (3.13)"),
        "{}: keep the required check names in the actionlint docs",
        path.display()
    );
}

#[test]
fn contributing_documents_semver_checks_and_version_bumps() {
    let path = repo_root().join("CONTRIBUTING.md");
    let text = read(&path);
    assert!(
        text.contains("cargo-semver-checks") && text.contains("semver-checks"),
        "{}: document the cargo-semver-checks job",
        path.display()
    );
    assert!(
        text.contains("0.(y+1).0") && text.contains("0.y.(z+1)"),
        "{}: document 0.y.z bump rules for intentional API breaks and additions",
        path.display()
    );
    assert!(
        text.contains("lint")
            && text.contains("test (ubuntu-latest)")
            && text.contains("python (3.11)")
            && text.contains("python (3.13)"),
        "{}: keep the required check names in the cargo-semver-checks docs",
        path.display()
    );
}

#[test]
fn package_cli_lists_zip_without_gnu_tar() {
    let path = repo_root().join(".github/scripts/package-cli.sh");
    let text = read(&path);
    assert!(
        !text.contains("listing=$(tar -tf \"$dest\")"),
        "{}: Git Bash GNU tar cannot list a zip; that fallback failed the v0.6.0 Windows release job",
        path.display()
    );
    assert!(
        text.contains("7z l -bd -slt") || text.contains("7z l -slt"),
        "{}: zip listing must use `7z l -slt` on windows-latest",
        path.display()
    );
    assert!(
        text.contains("/c/Windows/System32/tar.exe"),
        "{}: zip listing must fall back to Windows bsdtar",
        path.display()
    );
    assert!(
        text.contains("System.IO.Compression"),
        "{}: zip listing must fall back to PowerShell ZipFile",
        path.display()
    );
}

#[cfg(unix)]
#[test]
fn package_cli_list_zip_members_returns_the_inner_name() {
    let script = repo_root().join(".github/scripts/package-cli.sh");
    let dir = std::env::temp_dir().join(format!("pdfmd-zip-list-{}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    let inner = dir.join("pdfmd.exe");
    let zip_path = dir.join("pdfmd-x86_64-pc-windows-msvc.zip");
    fs::write(&inner, b"fake").unwrap();

    let python = ["python3", "python"]
        .into_iter()
        .find(|name| {
            Command::new(name)
                .args(["-c", "import zipfile"])
                .status()
                .map(|s| s.success())
                .unwrap_or(false)
        })
        .expect("python with zipfile is required to build a test zip");

    let status = Command::new(python)
        .args([
            "-c",
            "import sys, zipfile; z = zipfile.ZipFile(sys.argv[1], 'w'); z.write(sys.argv[2], arcname=sys.argv[3]); z.close()",
            zip_path.to_str().unwrap(),
            inner.to_str().unwrap(),
            "pdfmd.exe",
        ])
        .status()
        .unwrap();
    assert!(status.success(), "failed to write test zip");

    let output = Command::new("bash")
        .args([
            "-c",
            "source \"$1\"; list_zip_members \"$2\"",
            "package-cli-test",
            script.to_str().unwrap(),
            zip_path.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    let _ = fs::remove_dir_all(&dir);
    assert!(
        output.status.success(),
        "list_zip_members failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let listing = String::from_utf8_lossy(&output.stdout).replace('\r', "");
    assert_eq!(
        listing.trim(),
        "pdfmd.exe",
        "zip listing should be the inner name, got {listing:?}"
    );
}

#[test]
fn ci_packages_cli_archives_for_windows_and_linux() {
    let path = repo_root().join(".github/workflows/ci.yml");
    let text = read(&path);
    let jobs = job_blocks(&text);

    let gate = jobs
        .iter()
        .find(|(name, _)| name == "package-cli-gate")
        .unwrap_or_else(|| panic!("{}: missing package-cli-gate job", path.display()));
    assert!(
        gate.1.contains(r"\.github/scripts/")
            && gate.1.contains(r"release\.yml")
            && gate.1.contains(r"Cargo\.toml")
            && gate.1.contains("src/bin"),
        "{}: package-cli-gate must watch the packaging paths",
        path.display()
    );

    let job = jobs
        .iter()
        .find(|(name, _)| name == "package-cli")
        .unwrap_or_else(|| panic!("{}: missing package-cli job", path.display()));
    assert!(
        job.1.contains("package-cli-gate"),
        "{}: package-cli must wait on the path gate so unrelated PRs stay fast",
        path.display()
    );
    assert!(
        job.1.contains("package-cli.sh")
            && job.1.contains("x86_64-pc-windows-msvc")
            && job.1.contains("x86_64-unknown-linux-musl")
            && job.1.contains("windows-latest")
            && job.1.contains("ubuntu-latest"),
        "{}: package-cli must run the packager for Windows and one Linux target",
        path.display()
    );
    assert!(
        job.1.contains("TARGET: ${{ matrix.target }}")
            && job.1.contains("package-cli.sh \"$TARGET\""),
        "{}: package-cli must pass the matrix target through env, not a run: interpolation",
        path.display()
    );
}

#[test]
fn release_cross_compiles_intel_macos_on_macos_latest() {
    let path = repo_root().join(".github/workflows/release.yml");
    let text = read(&path);
    assert!(
        text.contains("TARGET: ${{ matrix.target }}")
            && text.contains("package-cli.sh \"$TARGET\""),
        "{}: binaries must pass the matrix target through env, not a run: interpolation",
        path.display()
    );
    assert!(
        text.contains("- os: macos-latest\n            target: x86_64-apple-darwin")
            || text.contains("- os: macos-latest\r\n            target: x86_64-apple-darwin"),
        "{}: x86_64-apple-darwin must stay on macos-latest (Apple Silicon cross-compile)",
        path.display()
    );
    assert!(
        !text.contains("os: macos-13"),
        "{}: macos-13 Intel runners are retired; do not send x86_64-apple-darwin there",
        path.display()
    );
    let script = read(&repo_root().join(".github/scripts/package-cli.sh"));
    assert!(
        script.contains("softwareupdate --install-rosetta --agree-to-license"),
        "package-cli.sh must install Rosetta 2 before running the x86_64 macOS binary on Apple Silicon"
    );
}
