use crate::types::Trend;
use std::collections::HashMap;
use std::path::Path;
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

const HALF_LIFE_SECS: f64 = 90.0 * 24.0 * 3600.0;

pub struct FileChurn {
    pub weighted_commits: f64,
    pub added: u64,
    pub deleted: u64,
    pub timestamps: Vec<i64>,
}

impl FileChurn {
    pub fn total_commits(&self) -> usize {
        self.timestamps.len()
    }

    pub fn trend(&self) -> Trend {
        compute_trend(&self.timestamps)
    }
}

pub fn collect_churn(
    cwd: &Path,
    exists: impl Fn(&str) -> bool,
) -> std::io::Result<HashMap<String, FileChurn>> {
    let out = Command::new("git")
        .args([
            "log",
            "-z",
            "-M",
            "--numstat",
            "--no-merges",
            "--pretty=format:COMMIT %H %at",
        ])
        .current_dir(cwd)
        .output()?;

    if !out.status.success() {
        return Err(std::io::Error::other("git log failed"));
    }

    let raw = String::from_utf8_lossy(&out.stdout);
    Ok(parse_git_log(&raw, exists))
}

fn now_secs() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

struct Change<'a> {
    path: &'a str,
    renamed_to: &'a str,
    added: u64,
    deleted: u64,
    ts: i64,
}

fn parse_git_log(raw: &str, exists: impl Fn(&str) -> bool) -> HashMap<String, FileChurn> {
    let (changes, renames) = read_changes(raw);
    let mut stats: HashMap<String, FileChurn> = HashMap::new();
    let now = now_secs();

    for change in changes {
        let Some(path) = current_path(&change, &renames, &exists) else {
            continue;
        };
        let decay = (-(now - change.ts as f64) * std::f64::consts::LN_2 / HALF_LIFE_SECS).exp();
        let entry = stats.entry(path.to_string()).or_insert(FileChurn {
            weighted_commits: 0.0,
            added: 0,
            deleted: 0,
            timestamps: Vec::new(),
        });
        entry.weighted_commits += decay;
        entry.added += change.added;
        entry.deleted += change.deleted;
        entry.timestamps.push(change.ts);
    }

    stats
}

// with -z a rename is "added\tdeleted\t" and then the old and new path as separate records
fn read_changes(raw: &str) -> (Vec<Change<'_>>, HashMap<&str, &str>) {
    let mut changes = Vec::new();
    let mut renames = HashMap::new();
    let mut later_name: HashMap<&str, &str> = HashMap::new();
    let mut renamed_here: Vec<(&str, &str)> = Vec::new();
    let mut ts: i64 = 0;
    let mut records = raw.split('\0');

    while let Some(mut record) = records.next() {
        if let Some(rest) = record.strip_prefix("COMMIT ") {
            let (header, first) = rest.split_once('\n').unwrap_or((rest, ""));
            ts = header.split(' ').nth(1).and_then(|s| s.parse().ok()).unwrap_or(0);
            record = first;
            later_name.extend(renamed_here.drain(..));
        }
        let mut fields = record.splitn(3, '\t');
        let (Some(added), Some(deleted), Some(mut path)) =
            (fields.next(), fields.next(), fields.next())
        else {
            continue;
        };
        if path.is_empty() {
            let (Some(old), Some(new)) = (records.next(), records.next()) else {
                break;
            };
            renames.entry(old).or_insert(new);
            renamed_here.push((old, later_name.get(new).copied().unwrap_or(new)));
            path = new;
        }
        let (Ok(added), Ok(deleted)) = (added.parse(), deleted.parse()) else {
            continue;
        };
        if ts != 0 && path.ends_with(".java") {
            let renamed_to = later_name.get(path).copied().unwrap_or(path);
            changes.push(Change { path, renamed_to, added, deleted, ts });
        }
    }

    (changes, renames)
}

fn current_path<'a>(
    change: &Change<'a>,
    renames: &HashMap<&'a str, &'a str>,
    exists: impl Fn(&str) -> bool,
) -> Option<&'a str> {
    if exists(change.renamed_to) {
        return Some(change.renamed_to);
    }
    let mut path = change.path;
    let mut seen = vec![path];
    while !exists(path) {
        path = renames.get(path).copied()?;
        if seen.contains(&path) {
            return None;
        }
        seen.push(path);
    }
    Some(path)
}

fn compute_trend(timestamps: &[i64]) -> Trend {
    if timestamps.len() < 2 {
        return Trend::Stable;
    }
    let min_ts = *timestamps.iter().min().unwrap();
    let max_ts = *timestamps.iter().max().unwrap();
    if min_ts == max_ts {
        return Trend::Stable;
    }
    let midpoint = min_ts + (max_ts - min_ts) / 2;
    let recent = timestamps.iter().filter(|&&t| t > midpoint).count();
    let older = timestamps.iter().filter(|&&t| t <= midpoint).count();
    if older < 1 {
        return Trend::Stable;
    }
    let ratio = recent as f64 / older as f64;
    if ratio > 1.5 {
        Trend::Accelerating
    } else if ratio < 0.67 {
        Trend::Cooling
    } else {
        Trend::Stable
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn churn(raw: &str, existing: &[&str]) -> HashMap<String, FileChurn> {
        parse_git_log(raw, |p| existing.contains(&p))
    }

    #[test]
    fn deleted_files_are_not_counted() {
        let raw = "COMMIT a 200\n1\t1\tsrc/A.java\09\t9\tsrc/Gone.java\0\0COMMIT b 100\n5\t0\tsrc/A.java\0";
        let stats = churn(raw, &["src/A.java"]);
        assert_eq!(stats.len(), 1);
        assert_eq!(stats["src/A.java"].total_commits(), 2);
        assert_eq!(stats["src/A.java"].added, 6);
    }

    #[test]
    fn history_follows_a_file_through_its_renames() {
        let raw = "COMMIT a 400\n1\t0\tnew/C.java\0\0COMMIT b 300\n2\t1\t\0old/B.java\0new/C.java\0\0\
                   COMMIT c 200\n0\t0\t\0old/A.java\0old/B.java\0\0COMMIT d 100\n10\t0\told/A.java\0";
        let stats = churn(raw, &["new/C.java"]);
        assert_eq!(stats.len(), 1);
        assert_eq!(stats["new/C.java"].total_commits(), 4);
        assert_eq!(stats["new/C.java"].added, 13);
    }

    // the other branch still edits the old name, and its commit shows up before the rename
    #[test]
    fn edits_from_a_parallel_branch_land_on_the_new_name() {
        let raw = "COMMIT a 300\n4\t0\tA.java\0\0COMMIT b 200\n0\t0\t\0A.java\0B.java\0";
        let stats = churn(raw, &["B.java"]);
        assert_eq!(stats["B.java"].total_commits(), 2);
    }

    #[test]
    fn reused_name_starts_from_zero() {
        let raw = "COMMIT a 300\n4\t0\tA.java\0\0COMMIT b 200\n0\t0\t\0A.java\0B.java\0\0\
                   COMMIT c 100\n9\t0\tA.java\0";
        let stats = churn(raw, &["A.java", "B.java"]);
        assert_eq!(stats["A.java"].total_commits(), 1);
        assert_eq!(stats["B.java"].total_commits(), 2);
    }

    #[test]
    fn swapped_names_swap_their_history() {
        let raw = "COMMIT a 200\n0\t0\t\0A.java\0B.java\00\t0\t\0B.java\0A.java\0\0\
                   COMMIT b 100\n7\t0\tA.java\0";
        let stats = churn(raw, &["A.java", "B.java"]);
        assert_eq!(stats["A.java"].added, 0);
        assert_eq!(stats["B.java"].added, 7);
    }

    #[test]
    fn rename_dropped_in_a_merge_keeps_the_history() {
        let raw = "COMMIT a 200\n0\t0\t\0A.java\0B.java\0\0COMMIT b 100\n7\t0\tA.java\0";
        assert_eq!(churn(raw, &["A.java"])["A.java"].added, 7);
    }

    #[test]
    fn rename_loop_between_deleted_files_ends() {
        let raw = "COMMIT a 200\n0\t0\t\0A.java\0B.java\0\0COMMIT b 100\n0\t0\t\0B.java\0A.java\0";
        assert!(churn(raw, &["C.java"]).is_empty());
    }

    #[test]
    fn binary_and_other_files_are_skipped() {
        let raw = "COMMIT a 200\n-\t-\tlogo.png\03\t0\tpom.xml\01\t0\tsrc/Año.java\0";
        let stats = churn(raw, &["src/Año.java", "pom.xml", "logo.png"]);
        assert_eq!(stats.keys().collect::<Vec<_>>(), ["src/Año.java"]);
    }
}
