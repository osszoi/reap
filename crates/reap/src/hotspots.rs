use crate::churn::collect_churn;
use crate::java::graph::ModuleGraph;
use crate::types::{Hotspot, Trend};
use std::collections::HashMap;
use std::path::{Path, MAIN_SEPARATOR};

#[derive(Clone)]
struct FileMetrics {
    density: f64,
    fan_in: usize,
    loc: usize,
}

struct Row {
    path: String,
    weighted: f64,
    commits: usize,
    churn_lines: u64,
    trend: Trend,
    metrics: FileMetrics,
}

pub fn analyze_hotspots(
    cwd: &Path,
    graph: &ModuleGraph,
    min_commits: usize,
) -> std::io::Result<Vec<Hotspot>> {
    let metrics = index_metrics(graph, cwd);
    let churn = collect_churn(cwd, |path| metrics.contains_key(path))?;

    let rows: Vec<Row> = churn
        .into_iter()
        .map(|(path, c)| Row {
            metrics: metrics[&path].clone(),
            path,
            weighted: c.weighted_commits,
            commits: c.total_commits(),
            churn_lines: c.added + c.deleted,
            trend: c.trend(),
        })
        .filter(|r| r.commits >= min_commits)
        .collect();

    let max_weighted = rows.iter().map(|r| r.weighted).fold(0.0_f64, f64::max);
    let max_density = rows.iter().map(|r| r.metrics.density).fold(0.0_f64, f64::max);

    let mut hotspots: Vec<Hotspot> = rows
        .iter()
        .map(|r| {
            let norm_churn = if max_weighted > 0.0 { r.weighted / max_weighted } else { 0.0 };
            let norm_density =
                if max_density > 0.0 { r.metrics.density / max_density } else { 0.0 };
            Hotspot {
                file: r.path.clone(),
                score: round1(norm_churn * norm_density * 100.0),
                weighted_commits: round2(r.weighted),
                total_commits: r.commits,
                loc: r.metrics.loc,
                churn_lines: r.churn_lines,
                density: round2(r.metrics.density),
                fan_in: r.metrics.fan_in,
                trend: r.trend,
            }
        })
        .collect();

    rank(&mut hotspots);
    Ok(hotspots)
}

fn rank(hotspots: &mut [Hotspot]) {
    hotspots.sort_by(|a, b| b.score.total_cmp(&a.score).then_with(|| a.file.cmp(&b.file)));
}

fn index_metrics(graph: &ModuleGraph, cwd: &Path) -> HashMap<String, FileMetrics> {
    graph
        .files
        .iter()
        .enumerate()
        .map(|(id, file)| {
            let rel = file.path.strip_prefix(cwd).unwrap_or(&file.path);
            let total_cyclomatic: u32 = file.functions.iter().map(|f| f.cyclomatic as u32).sum();
            let density = if file.line_count > 0 {
                total_cyclomatic as f64 / file.line_count as f64
            } else {
                0.0
            };
            (
                rel.to_string_lossy().replace(MAIN_SEPARATOR, "/"),
                FileMetrics { density, fan_in: graph.fan_in(id), loc: file.line_count as usize },
            )
        })
        .collect()
}

fn round1(x: f64) -> f64 {
    (x * 10.0).round() / 10.0
}

fn round2(x: f64) -> f64 {
    (x * 100.0).round() / 100.0
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hotspot(file: &str, score: f64) -> Hotspot {
        Hotspot {
            file: file.into(),
            score,
            weighted_commits: 1.0,
            total_commits: 1,
            loc: 1,
            churn_lines: 1,
            density: 0.1,
            fan_in: 0,
            trend: Trend::Stable,
        }
    }

    #[test]
    fn same_score_goes_by_path() {
        let mut hotspots =
            vec![hotspot("c.java", 10.0), hotspot("a.java", 10.0), hotspot("z.java", 50.0), hotspot("b.java", 10.0)];
        rank(&mut hotspots);
        let files: Vec<&str> = hotspots.iter().map(|h| h.file.as_str()).collect();
        assert_eq!(files, ["z.java", "a.java", "b.java", "c.java"]);
    }
}
