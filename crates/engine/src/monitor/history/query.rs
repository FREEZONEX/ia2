//! Downsample selected windows without silently discarding points.
use super::{Historian, HistoryPoint, HistoryResponse, HistorySeries, Recording};
use serde::Deserialize;
use std::collections::HashSet;

const MAX_FILTER: usize = 256;
const MAX_SERIES: usize = 4096;
const MAX_POINTS: usize = 131_072;

#[derive(Debug, thiserror::Error)]
pub enum HistoryError {
    #[error("No previous sampled run for this project")]
    NoPrevious,
    #[error("History supports up to {MAX_FILTER} distinct names per explicit filter")]
    InvalidFilter,
    #[error("History exceeds {MAX_SERIES} series. Specify vars to narrow the query")]
    SeriesLimit,
    #[error(
        "History exceeds {MAX_POINTS} points. Increase step_ms or narrow vars or the time window"
    )]
    PointLimit,
}

/// Both HTTP hosts parse the same filters. Repeated names cost one series.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HistoryQuery {
    #[serde(default)]
    pub vars: String,
    #[serde(default)]
    pub from_us: u64,
    #[serde(default)]
    pub to_us: u64,
    #[serde(default = "default_step_ms")]
    pub step_ms: u64,
}

fn default_step_ms() -> u64 {
    1_000
}

impl HistoryQuery {
    pub fn resolve(
        &self,
        historian: &Historian,
        previous: bool,
    ) -> Result<HistoryResponse, HistoryError> {
        let mut seen = HashSet::new();
        let mut names = Vec::new();
        for name in self.vars.split(',').map(str::trim) {
            if !name.is_empty() && seen.insert(name) {
                if names.len() == MAX_FILTER {
                    return Err(HistoryError::InvalidFilter);
                }
                names.push(name.to_owned());
            }
        }
        historian.query_run(previous, &names, self.from_us, self.to_us, self.step_ms)
    }
}

impl Historian {
    /// Empty filters select all series. A query either covers the entire
    /// requested window or returns an error. Never truncate silently.
    pub fn query(
        &self,
        vars: &[String],
        from_us: u64,
        to_us: u64,
        step_ms: u64,
    ) -> Result<HistoryResponse, HistoryError> {
        self.query_run(false, vars, from_us, to_us, step_ms)
    }

    fn query_run(
        &self,
        previous: bool,
        vars: &[String],
        from_us: u64,
        to_us: u64,
        step_ms: u64,
    ) -> Result<HistoryResponse, HistoryError> {
        let (recording, previous_run_id) = {
            let windows = self.inner.read();
            if previous {
                (
                    windows.previous.clone().ok_or(HistoryError::NoPrevious)?,
                    None,
                )
            } else {
                (
                    windows.current.clone(),
                    windows.previous.as_ref().and_then(|w| w.run_id.clone()),
                )
            }
        };
        let mut reply = recording.query(vars, from_us, to_us, step_ms, self.sample_interval_us)?;
        reply.previous_run_id = previous_run_id.as_deref().map(String::from);
        Ok(reply)
    }
}

impl Recording {
    fn query(
        &self,
        vars: &[String],
        from_us: u64,
        to_us: u64,
        step_ms: u64,
        sample_interval_us: u64,
    ) -> Result<HistoryResponse, HistoryError> {
        let all = vars.is_empty();
        let count = if all { self.names.len() } else { vars.len() };
        if count > MAX_SERIES {
            return Err(HistoryError::SeriesLimit);
        }
        let step_us = step_ms.max(1).saturating_mul(1000);
        let mut oldest = None::<u64>;
        let mut budget = MAX_POINTS;
        let mut series = Vec::with_capacity(count);
        let start = self.frames.partition_point(|f| f.timestamp < from_us);
        let end = if to_us == 0 {
            self.frames.len()
        } else {
            self.frames
                .partition_point(|f| f.timestamp <= to_us)
                .max(start)
        };
        let selected = self.frames.range(start..end);
        let slots = selected
            .clone()
            .next_back()
            .map_or(0, |f| (f.timestamp - from_us) / step_us + 1);
        let reserve = (end - start)
            .min(slots as usize)
            .min(MAX_POINTS / count.max(1));
        let mut collect = |name: &str, column: Option<usize>| -> Result<(), HistoryError> {
            let mut points = vec![];
            if let Some(i) = column {
                if let Some(t) = self
                    .frames
                    .iter()
                    .find_map(|f| f.get(i).map(|_| f.timestamp))
                {
                    oldest = Some(oldest.map_or(t, |prev| prev.min(t)));
                }
                points.reserve_exact(reserve);
                for frame in selected.clone() {
                    let t = frame.timestamp;
                    let Some(cell) = frame.get(i) else { continue };
                    let bucket = t - (t - from_us) % step_us;
                    HistoryPoint::add(&mut points, bucket, cell.value, cell.stale, &mut budget)?;
                }
            }
            series.push(HistorySeries {
                name: name.to_owned(),
                points,
            });
            Ok(())
        };
        if all {
            for (i, name) in self.names.iter().enumerate() {
                collect(name, Some(i))?;
            }
            series.sort_unstable_by(|a, b| a.name.cmp(&b.name));
        } else {
            for name in vars {
                collect(name, self.names.get_index_of(name.as_str()))?;
            }
        }
        Ok(HistoryResponse {
            run_id: self.run_id.as_deref().map(String::from),
            previous_run_id: None,
            series,
            oldest_us: oldest.unwrap_or(0),
            sample_interval_us,
        })
    }
}

impl HistoryPoint {
    fn add(
        points: &mut Vec<Self>,
        bucket: u64,
        v: f64,
        stale: bool,
        remaining: &mut usize,
    ) -> Result<(), HistoryError> {
        if let Some(last) = points.last_mut().filter(|p| p.t_us == bucket) {
            last.min = last.min.min(v);
            last.max = last.max.max(v);
            last.v = v;
            if stale {
                last.stale = Some(true);
            }
        } else {
            *remaining = remaining.checked_sub(1).ok_or(HistoryError::PointLimit)?;
            points.push(HistoryPoint {
                t_us: bucket,
                min: v,
                max: v,
                v,
                stale: stale.then_some(true),
            });
        }
        Ok(())
    }
}
