//! `caimanos node usage` and `caimanos vm usage`: what a node or a machine
//! used over the last hour, day, week or thirty days.

use clap::{Args, ValueEnum};
use serde_json::{json, Value};

use crate::fail::Done;
use crate::output::{Column, Format};
use crate::Run;

const POINTS: &[Column] = &[("when", &["at"]), ("cpu %", &["cpuPct"]), ("cpu % peak", &["cpuPctMax"]), ("memory mib", &["memMib"]), ("memory mib peak", &["memMibMax"])];

#[derive(Clone, Copy, ValueEnum)]
pub enum Range {
    /// A point every 20 seconds.
    Hour,
    /// A point every 2 minutes.
    Day,
    /// A point every 15 minutes.
    Week,
    /// A point every hour, for thirty days.
    Month,
}

#[derive(Args)]
pub struct Asked {
    /// How far back.
    #[arg(long, value_enum, default_value = "hour")]
    pub range: Range,
    /// Show only the last N points that have a reading; 0 for all of them.
    #[arg(short = 'n', long, default_value_t = 20, value_name = "N")]
    pub last: usize,
}

/// When a point starts, to the second and in UTC: 2026-12-22 13:05:20
pub fn when(secs: i64) -> String {
    let (days, rest) = (secs.div_euclid(86_400), secs.rem_euclid(86_400));
    // Days since 1970 to a date, by the civil-from-days rule.
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let (d, m) = (doy - (153 * mp + 2) / 5 + 1, if mp < 10 { mp + 3 } else { mp - 9 });
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!("{y:04}-{m:02}-{d:02} {:02}:{:02}:{:02}", rest / 3600, rest % 3600 / 60, rest % 60)
}

/// The points that have a reading, as rows; and of all of them the
/// average and the peak of processor and of memory.
pub fn read(answer: &Value) -> (Vec<Value>, Option<[f64; 4]>) {
    let rows: Vec<Value> = answer["points"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|p| p[1].is_number())
        .map(|p| json!({ "at": when(p[0].as_i64().unwrap_or(0)), "cpuPct": p[1], "cpuPctMax": p[2], "memMib": p[3], "memMibMax": p[4] }))
        .collect();
    if rows.is_empty() {
        return (rows, None);
    }
    let of = |key: &str| -> Vec<f64> { rows.iter().filter_map(|r| r[key].as_f64()).collect() };
    let n = rows.len() as f64;
    let all = [of("cpuPct").iter().sum::<f64>() / n, of("cpuPctMax").into_iter().fold(0.0, f64::max), of("memMib").iter().sum::<f64>() / n, of("memMibMax").into_iter().fold(0.0, f64::max)];
    (rows, Some(all))
}

pub async fn show(run: &mut Run, path: &str, asked: &Asked) -> Done {
    let range = match asked.range {
        Range::Hour => "hour",
        Range::Day => "day",
        Range::Week => "week",
        Range::Month => "month",
    };
    let answer = run.api.get(&format!("{path}?range={range}")).await?;
    let (rows, all) = read(&answer);
    if run.out.format == Format::Table {
        let who = [&answer["name"], &answer["id"]].into_iter().find_map(|v| v.as_str()).unwrap_or("the cluster");
        let kept_by = match answer["nodes"].as_array() {
            Some(nodes) => nodes.iter().filter_map(|n| n.as_str()).collect::<Vec<_>>().join(", "),
            None => answer["node"].as_str().unwrap_or("?").to_string(),
        };
        // A node that did not answer may keep a piece that is not shown.
        let missing: Vec<&str> = answer["missing"].as_array().into_iter().flatten().filter_map(|n| n.as_str()).collect();
        if !missing.is_empty() {
            run.out.say(format!("NOT ANSWERING: {}. What {} kept is not in what follows.", missing.join(", "), if missing.len() == 1 { "it" } else { "they" }));
        }
        let total = answer["points"].as_array().map_or(0, Vec::len);
        match all {
            Some([cpu, cpu_peak, mem, mem_peak]) => {
                run.out.say(format!(
                    "{who}, last {range}, kept by {kept_by}: {} of {total} points have a reading (one every {} s). Times are UTC.",
                    rows.len(),
                    answer["stepSecs"]
                ));
                let of = answer["memTotalMib"].as_u64().map(|t| format!(" of {t}")).unwrap_or_default();
                run.out.say(format!("Processor: {cpu:.1} % on average, {cpu_peak:.1} % at its peak. Memory: {mem:.0} MiB on average, {mem_peak:.0} MiB at its peak{of}."));
            }
            None => run.out.say(format!("{who}: no reading in the last {range}.")),
        }
    }
    let from = if asked.last == 0 { 0 } else { rows.len().saturating_sub(asked.last) };
    if !rows.is_empty() || run.out.format != Format::Table {
        run.out.rows(&answer, &rows[from..], POINTS);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_time_reads_as_a_date() {
        assert_eq!(when(0), "1970-01-01 00:00:00");
        assert_eq!(when(1_800_000_000), "2027-01-15 08:00:00");
        assert_eq!(when(1_709_251_199), "2024-02-29 23:59:59");
    }

    #[test]
    fn only_points_with_a_reading_count() {
        let answer = json!({ "points": [[0, null, null, null, null], [20, 10.0, 30.0, 1000, 1100], [40, 30.0, 90.0, 2000, 2500]] });
        let (rows, all) = read(&answer);
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0]["at"], "1970-01-01 00:00:20");
        assert_eq!(all, Some([20.0, 90.0, 1500.0, 2500.0]));
        assert_eq!(read(&json!({ "points": [[0, null, null, null, null]] })).1, None);
    }
}
