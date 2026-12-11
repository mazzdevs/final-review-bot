use crate::{credential_check, digest, gh, git, read_bounded, valid_sha, Result, MAX_BYTES};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashSet;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PrRef {
    pub repo: String,
    pub number: u64,
}

pub fn valid_repo(repo: &str) -> bool {
    let parts: Vec<_> = repo.split('/').collect();
    parts.len() == 2
        && parts.iter().all(|part| {
            !part.is_empty()
                && *part != "."
                && *part != ".."
                && part
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
        })
}

pub fn parse_pr(text: &str) -> Result<PrRef> {
    let (repo, number) = if let Some(rest) = text.strip_prefix("https://github.com/") {
        rest.split_once("/pull/")
            .ok_or("expected a GitHub pull request URL")?
    } else {
        text.split_once('#').ok_or("expected owner/repo#number")?
    };
    if !valid_repo(repo) || number.is_empty() || !number.bytes().all(|b| b.is_ascii_digit()) {
        return Err("invalid PR reference".into());
    }
    let number: u64 = number.parse().map_err(|_| "invalid PR number")?;
    if number == 0 {
        return Err("PR number must be positive".into());
    }
    Ok(PrRef {
        repo: repo.into(),
        number,
    })
}

pub fn safe_path(path: &str) -> bool {
    !path.is_empty()
        && path.len() <= 1024
        && !path.starts_with('/')
        && !path.chars().any(char::is_control)
        && path
            .split('/')
            .all(|p| !p.is_empty() && p != "." && p != ".." && p != ".git")
        && !path.rsplit('/').next().unwrap_or("").starts_with(".env")
        && ![".pem", ".p8", ".key", ".der", ".p12"]
            .iter()
            .any(|s| path.to_ascii_lowercase().ends_with(s))
}

fn encoded_path(path: &str) -> String {
    path.bytes()
        .map(|b| {
            if b.is_ascii_alphanumeric() || b"-._~/".contains(&b) {
                (b as char).to_string()
            } else {
                format!("%{b:02X}")
            }
        })
        .collect()
}

pub fn file(repo: &str, revision: &str, path: &str) -> Result<String> {
    if !valid_repo(repo) || !valid_sha(revision) || !safe_path(path) {
        return Err("invalid pinned source reference".into());
    }
    let url = format!(
        "repos/{repo}/contents/{}?ref={revision}",
        encoded_path(path)
    );
    let text = gh(&["api", &url, "-H", "Accept: application/vnd.github.raw+json"])?;
    if text.contains('\0') {
        return Err("binary source is unsupported; refusing incomplete review".into());
    }
    credential_check(&text)?;
    Ok(text)
}

fn api(path: &str) -> Result<Value> {
    serde_json::from_str(&gh(&["api", path])?).map_err(|_| "invalid GitHub JSON".into())
}
fn text<'a>(value: &'a Value, pointer: &str) -> Result<&'a str> {
    value
        .pointer(pointer)
        .and_then(Value::as_str)
        .ok_or_else(|| format!("GitHub metadata missing {pointer}"))
}
fn count(value: &Value, field: &str) -> Result<usize> {
    value[field]
        .as_u64()
        .and_then(|x| usize::try_from(x).ok())
        .ok_or_else(|| format!("GitHub metadata missing {field}"))
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Source {
    pub id: String,
    pub kind: String,
    pub repo: String,
    pub revision: String,
    pub path: String,
    pub sha256: String,
    pub content: String,
}

impl Source {
    pub fn new(
        kind: &str,
        repo: &str,
        revision: &str,
        path: &str,
        content: String,
    ) -> Result<Self> {
        credential_check(&content)?;
        Ok(Self {
            id: format!("{kind}:{repo}@{revision}:{path}"),
            kind: kind.into(),
            repo: repo.into(),
            revision: revision.into(),
            path: path.into(),
            sha256: digest(content.as_bytes())?,
            content,
        })
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PrSnapshot {
    pub reference: PrRef,
    pub title: String,
    pub head: String,
    pub base: String,
    pub base_branch_head: String,
    pub changed_files: usize,
    pub changed_lines: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Evidence {
    pub prs: Vec<PrSnapshot>,
    pub sources: Vec<Source>,
    pub limitations: Vec<String>,
}

fn read_local_file(dir: &Path, path: &str) -> Result<String> {
    if !safe_path(path) {
        return Err("unsafe or potentially secret local file path".into());
    }
    let full = dir.join(path);
    let text = read_bounded(&full, MAX_BYTES / 2)?;
    if text.contains('\0') {
        return Err("binary source is unsupported; refusing incomplete review".into());
    }
    credential_check(&text)?;
    Ok(text)
}

fn untracked_diff_block(path: &str, content: &str) -> String {
    let lines: Vec<&str> = content.lines().collect();
    let count = lines.len();
    let mut out = format!(
        "diff --git a/{path} b/{path}\nnew file mode 100644\n--- /dev/null\n+++ b/{path}\n"
    );
    if count > 0 {
        out.push_str(&format!("@@ -0,0 +1,{count} @@\n"));
        for line in lines {
            out.push('+');
            out.push_str(line);
            out.push('\n');
        }
    }
    out
}

pub fn parse_local_dir(value: &str) -> Result<(Option<String>, PathBuf)> {
    let (scope, raw_path) = match value.split_once('=') {
        Some((scope, path)) if valid_repo(scope) => (Some(scope.to_owned()), path),
        _ => (None, value),
    };
    if raw_path.is_empty() {
        return Err("local directory path must not be empty".into());
    }
    Ok((scope, PathBuf::from(raw_path)))
}

impl Evidence {
    pub fn snapshot(refs: &[PrRef], contexts: &[String]) -> Result<Self> {
        Self::snapshot_with_local(refs, contexts, &[])
    }
    pub fn snapshot_with_local(
        refs: &[PrRef],
        contexts: &[String],
        local_dirs: &[(Option<String>, PathBuf)],
    ) -> Result<Self> {
        for (scope, dir) in local_dirs {
            if let Some(repo) = scope {
                if !valid_repo(repo) || !refs.iter().any(|r| r.repo.eq_ignore_ascii_case(repo)) {
                    return Err("local-dir scope must name a selected PR repository".into());
                }
            } else if refs.len() > 1 {
                return Err(
                    "unscoped --local-dir is only allowed with a single PR; use OWNER/REPO=PATH"
                        .into(),
                );
            }
            if !dir.is_dir() {
                return Err("local directory does not exist".into());
            }
        }
        let contexts = contexts
            .iter()
            .map(|value| {
                let (scope, path) = match value.split_once("::") {
                    Some((scope, path)) => {
                        if !valid_repo(scope)
                            || !refs.iter().any(|r| r.repo.eq_ignore_ascii_case(scope))
                        {
                            return Err(
                                "context scope must name a selected PR repository".to_string()
                            );
                        }
                        (Some(scope), path)
                    }
                    None => (None, value.as_str()),
                };
                if !safe_path(path) {
                    return Err("unsafe explicit context path".to_string());
                }
                Ok((scope, path))
            })
            .collect::<Result<Vec<_>>>()?;
        let mut result = Self { prs: Vec::new(), sources: Vec::new(), limitations: vec![
            "No tests or reviewed code were executed. A test's source is not a test execution record.".into(),
            "Only changed files, their base versions and explicitly requested context paths were retrieved; absence from this packet does not prove absence elsewhere in the repository.".into(),
            "PR descriptions are mutable author claims, not proof of historical CI coverage or LaunchDarkly SDK exposure. No live LD state was queried.".into(),
        ] };
        for reference in refs {
            let endpoint = format!("repos/{}/pulls/{}", reference.repo, reference.number);
            let meta = api(&endpoint)?;
            let head = text(&meta, "/head/sha")?.to_owned();
            let base_branch_head = text(&meta, "/base/sha")?.to_owned();
            if !valid_sha(&head) || !valid_sha(&base_branch_head) {
                return Err("GitHub returned invalid commit SHA".into());
            }
            let comparison = api(&format!(
                "repos/{}/compare/{base_branch_head}...{head}",
                reference.repo
            ))?;
            let base = text(&comparison, "/merge_base_commit/sha")?.to_owned();
            if !valid_sha(&base) {
                return Err("GitHub returned invalid merge-base SHA".into());
            }
            let local_dir = local_dirs
                .iter()
                .find(|(scope, _)| {
                    scope
                        .as_deref()
                        .is_none_or(|repo| repo.eq_ignore_ascii_case(&reference.repo))
                })
                .map(|(_, dir)| dir.as_path());
            if let Some(dir) = local_dir {
                let local_head = git(dir, &["rev-parse", "--verify", "HEAD"])?;
                if local_head.trim() != head {
                    return Err("local directory HEAD does not match PR head SHA".into());
                }
                git(dir, &["cat-file", "-e", &format!("{base}^{{commit}}")])?;
                let dirty_tracked: HashSet<String> = git(dir, &["diff", "--name-only", "HEAD"])?
                    .lines()
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned)
                    .collect();
                let name_status = git(dir, &["diff", "--name-status", &base])?;
                let untracked: Vec<String> =
                    git(dir, &["ls-files", "--others", "--exclude-standard"])?
                        .lines()
                        .filter(|s| !s.is_empty())
                        .map(str::to_owned)
                        .collect();
                let tracked_entries: Vec<&str> = name_status
                    .lines()
                    .filter(|l| !l.trim().is_empty())
                    .collect();
                let total = tracked_entries.len() + untracked.len();
                if total == 0 || total > 200 {
                    return Err("local PR overlay must have 1–200 changed files".into());
                }
                let mut diff = git(dir, &["diff", &base])?;
                let mut added_blocks = String::new();
                for path in &untracked {
                    let content = read_local_file(dir, path)?;
                    added_blocks.push_str(&untracked_diff_block(path, &content));
                }
                if !diff.is_empty() && !diff.ends_with('\n') && !added_blocks.is_empty() {
                    diff.push('\n');
                }
                diff.push_str(&added_blocks);
                let additions = diff
                    .lines()
                    .filter(|line| line.starts_with('+') && !line.starts_with("+++ "))
                    .count();
                let deletions = diff
                    .lines()
                    .filter(|line| line.starts_with('-') && !line.starts_with("--- "))
                    .count();
                let changed_lines = additions + deletions;
                let diff_rev = if dirty_tracked.is_empty() && untracked.is_empty() {
                    head.as_str()
                } else {
                    "local-working-tree"
                };
                result.sources.push(Source::new(
                    "diff",
                    &reference.repo,
                    diff_rev,
                    "PR.diff",
                    diff,
                )?);
                result.sources.push(Source::new(
                    "author_claim",
                    &reference.repo,
                    &head,
                    "PR-description.md",
                    meta["body"].as_str().unwrap_or("").into(),
                )?);
                for line in tracked_entries {
                    let parts: Vec<&str> = line.split('\t').collect();
                    let status = parts.first().copied().unwrap_or("");
                    let (old_path, new_path) = if status.starts_with('R') || status.starts_with('C')
                    {
                        if parts.len() < 3 {
                            return Err("invalid git rename status line".into());
                        }
                        (parts[1], parts[2])
                    } else {
                        if parts.len() < 2 {
                            return Err("invalid git diff status line".into());
                        }
                        (parts[1], parts[1])
                    };
                    if !safe_path(new_path) || !safe_path(old_path) {
                        return Err("unsafe or potentially secret changed-file path".into());
                    }
                    if status != "D" {
                        let rev = if dirty_tracked.contains(new_path) {
                            "local-working-tree"
                        } else {
                            head.as_str()
                        };
                        let content = read_local_file(dir, new_path)?;
                        result.add_local_content(
                            &reference.repo,
                            rev,
                            new_path,
                            "head_source",
                            content,
                        )?;
                    }
                    if status != "A" {
                        let content = git(dir, &["show", &format!("{base}:{old_path}")])?;
                        if content.contains('\0') {
                            return Err(
                                "binary source is unsupported; refusing incomplete review".into()
                            );
                        }
                        result.add_local_content(
                            &reference.repo,
                            &base,
                            old_path,
                            "base_source",
                            content,
                        )?;
                    }
                    result.check_size()?;
                }
                for path in &untracked {
                    let content = read_local_file(dir, path)?;
                    result.add_local_content(
                        &reference.repo,
                        "local-working-tree",
                        path,
                        "head_source",
                        content,
                    )?;
                    result.check_size()?;
                }
                for (scope, path) in &contexts {
                    if scope.is_none_or(|repo| repo.eq_ignore_ascii_case(&reference.repo)) {
                        let rev = if dirty_tracked.contains(*path)
                            || untracked.iter().any(|u| u == path)
                        {
                            "local-working-tree"
                        } else {
                            head.as_str()
                        };
                        let content = read_local_file(dir, path)?;
                        result.add_local_content(
                            &reference.repo,
                            rev,
                            path,
                            "context_source",
                            content,
                        )?;
                        result.check_size()?;
                    }
                }
                result.limitations.push(format!(
                    "Local working-tree overlay applied for {} on top of pinned commit {}; uncommitted/untracked local edits are included and are not pushed to GitHub.",
                    reference.repo, head
                ));
                result.prs.push(PrSnapshot {
                    reference: reference.clone(),
                    title: text(&meta, "/title")?.into(),
                    head,
                    base,
                    base_branch_head,
                    changed_files: total,
                    changed_lines,
                });
                continue;
            }
            let total = count(&meta, "changed_files")?;
            if total == 0 || total > 200 {
                return Err("PR must have 1–200 changed files; split or narrow large PRs".into());
            }
            let mut files = Vec::new();
            for page in 1..=total.div_ceil(100) {
                let batch = api(&format!("{endpoint}/files?per_page=100&page={page}"))?;
                files.extend(
                    batch
                        .as_array()
                        .ok_or("invalid PR file list")?
                        .iter()
                        .cloned(),
                );
            }
            if files.len() != total {
                return Err("incomplete PR file list".into());
            }
            let changed_lines = count(&meta, "additions")? + count(&meta, "deletions")?;
            let diff = gh(&[
                "api",
                &endpoint,
                "-H",
                "Accept: application/vnd.github.diff",
            ])?;
            if diff
                .lines()
                .filter(|line| line.starts_with("diff --git "))
                .count()
                != total
            {
                return Err("diff omitted files or contains unsupported encoding".into());
            }
            let additions = diff
                .lines()
                .filter(|line| line.starts_with('+') && !line.starts_with("+++ "))
                .count();
            let deletions = diff
                .lines()
                .filter(|line| line.starts_with('-') && !line.starts_with("--- "))
                .count();
            if additions != count(&meta, "additions")? || deletions != count(&meta, "deletions")? {
                return Err("diff line totals do not match GitHub metadata; possible truncation/binary change".into());
            }
            result.sources.push(Source::new(
                "diff",
                &reference.repo,
                &head,
                "PR.diff",
                diff,
            )?);
            result.sources.push(Source::new(
                "author_claim",
                &reference.repo,
                &head,
                "PR-description.md",
                meta["body"].as_str().unwrap_or("").into(),
            )?);
            for entry in files {
                let path = text(&entry, "/filename")?;
                if !safe_path(path) {
                    return Err("unsafe or potentially secret changed-file path".into());
                }
                let status = text(&entry, "/status")?;
                if status != "removed" {
                    result.add_file(&reference.repo, &head, path, "head_source")?;
                }
                if status != "added" {
                    let old_path = entry["previous_filename"].as_str().unwrap_or(path);
                    result.add_file(&reference.repo, &base, old_path, "base_source")?;
                }
                result.check_size()?;
            }
            for (scope, path) in &contexts {
                if scope.is_none_or(|repo| repo.eq_ignore_ascii_case(&reference.repo)) {
                    result.add_file(&reference.repo, &head, path, "context_source")?;
                    result.check_size()?;
                }
            }
            let again = api(&endpoint)?;
            if text(&again, "/head/sha")? != head || text(&again, "/base/sha")? != base_branch_head
            {
                return Err(
                    "PR head/base changed while collecting evidence; run again with a stable PR"
                        .into(),
                );
            }
            result.prs.push(PrSnapshot {
                reference: reference.clone(),
                title: text(&meta, "/title")?.into(),
                head,
                base,
                base_branch_head,
                changed_files: total,
                changed_lines,
            });
        }
        Ok(result)
    }
    fn add_local_content(
        &mut self,
        repo: &str,
        revision: &str,
        path: &str,
        kind: &str,
        content: String,
    ) -> Result<()> {
        if !self.sources.iter().any(|source| {
            source.repo == repo
                && source.revision == revision
                && source.path == path
                && source.kind == kind
        }) {
            self.sources
                .push(Source::new(kind, repo, revision, path, content)?);
        }
        Ok(())
    }
    fn add_file(&mut self, repo: &str, revision: &str, path: &str, kind: &str) -> Result<()> {
        if !self.sources.iter().any(|source| {
            source.repo == repo
                && source.revision == revision
                && source.path == path
                && source.kind == kind
        }) {
            let existing = self.sources.iter().find(|s| {
                s.repo == repo
                    && s.revision == revision
                    && s.path == path
                    && ["head_source", "base_source", "context_source"].contains(&s.kind.as_str())
            });
            let content = match existing {
                Some(source) => source.content.clone(),
                None => file(repo, revision, path)?,
            };
            self.sources
                .push(Source::new(kind, repo, revision, path, content)?);
        }
        Ok(())
    }
    pub fn check_size(&self) -> Result<()> {
        if self.sources.iter().map(|s| s.content.len()).sum::<usize>() > MAX_BYTES / 2 {
            return Err("evidence exceeds 2 MiB; no silent truncation is permitted".into());
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn refs_only_github_and_valid_numbers() {
        assert_eq!(
            parse_pr("https://github.com/owner/repo/pull/12").unwrap(),
            parse_pr("owner/repo#12").unwrap()
        );
        for bad in [
            "https://evil.example/o/r/pull/2",
            "o/r#0",
            "o/r#2?x=y",
            "o/../r#2",
            "o/r#-2",
            "o/r#2@main",
            "o/r#1\n",
        ] {
            assert!(parse_pr(bad).is_err(), "{bad}");
        }
    }
    #[test]
    fn paths_reject_credentials_and_traversal() {
        for bad in [
            ".env",
            "nested/.env.local",
            "../secret",
            "/root/.env",
            "x\ny",
            "a//b",
            "a/key.pem",
            ".git/config",
        ] {
            assert!(!safe_path(bad), "{bad}");
        }
        assert!(safe_path("src/env.rs"));
        assert_eq!(encoded_path("src/a b.ts"), "src/a%20b.ts");
    }
    #[test]
    fn local_dir_parsing_and_untracked_diff() {
        let (scope, path) = parse_local_dir("owner/repo=/tmp/wt").unwrap();
        assert_eq!(scope.as_deref(), Some("owner/repo"));
        assert_eq!(path, PathBuf::from("/tmp/wt"));
        let (scope, path) = parse_local_dir("/tmp/wt").unwrap();
        assert!(scope.is_none());
        assert_eq!(path, PathBuf::from("/tmp/wt"));
        assert!(parse_local_dir("").is_err());
        let block = untracked_diff_block("e2e/a.test.ts", "test('x', () => {});\n");
        assert!(block.contains("+++ b/e2e/a.test.ts"));
        assert!(block.contains("+test('x', () => {});"));
    }
}
