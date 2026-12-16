//! Resolve all public slots and names once. Recyclable frames keep the
//! scan independent of formatting, slow subscribers and the UI refresh rate.
use super::{Bindings, DeviceHealth, InputQuality, VarAccess, VarSnapshot, VarValue};
use crate::capture::Capture;
use ia2_st::{DebugInfo, Vm};
use indexmap::IndexMap;
use std::collections::HashMap;
use std::sync::Arc;
use tokio::sync::mpsc;

/// Bound the backlog for large projects. The target is an estimate for
/// scalar and text payloads, not a limit on allocations made by adapters.
/// Tokio rounds capacity up, so select the lower power of two.
pub(super) fn queue_len(units: &[super::ProgramUnit]) -> usize {
    let mut bytes = 1;
    for unit in units {
        for v in &unit.compiled.debug().variables {
            bytes += std::mem::size_of::<VarValue>()
                + v.name.len()
                + v.type_name.len()
                + unit.instance.len()
                + 32
                + 5 * v.text_capacity().unwrap_or(0);
        }
    }
    let frames = (16 * 1024 * 1024 / bytes).clamp(2, 64);
    1usize << frames.ilog2()
}

/// JSON number consumers must not silently alias neighboring 64-bit counts.
/// Alarms and northbound clients still have the original, typed bits.
fn chart_value(symbol: &ia2_st::Symbol, bits: u64) -> Option<f64> {
    crate::monitor::exact_number(symbol.scalar?.decode(bits)?)
}

/// Only the renderer walks names and public symbol descriptors.
struct Tag {
    unit: usize,
    index: usize,
    name: String,
    input: Option<(usize, InputQuality)>,
    access: VarAccess,
    text: Option<usize>,
}

struct Text {
    unit: usize,
    index: usize,
    capacity: usize,
}

struct Input {
    unit: usize,
    quality_index: usize,
    device: Option<usize>,
}

struct Frame {
    sequence: u64,
    bits: Vec<u64>,
    text: Vec<Vec<u16>>,
    stale: Vec<bool>,
    health: Arc<Vec<DeviceHealth>>,
    timestamp_us: u64,
    scan_count: u64,
}

/// A slot's type, name, permissions and input mapping are immutable
/// for this run. Compare exact bits, text and source quality. Equality
/// of the display strings would lose width and floating-point details.
impl Tag {
    fn render(
        &self,
        symbol: &ia2_st::Symbol,
        frame: &Frame,
        i: usize,
        previous: Option<&VarSnapshot>,
        old_text: &[Vec<u16>],
    ) -> (Arc<VarValue>, bool) {
        let bits = frame.bits[i];
        let stale = self.input.as_ref().is_some_and(|(n, _)| frame.stale[*n]);
        if let Some(last) = previous {
            let value = &last.vars[i];
            if value.bits == bits
                && value.input.as_ref().is_some_and(|q| q.stale) == stale
                && self.text.is_none_or(|n| old_text[n] == frame.text[n])
            {
                return (value.clone(), false);
            }
        }
        let text = self.text.map(|n| frame.text[n].as_slice());
        let input = self
            .input
            .as_ref()
            .map(|(_, q)| InputQuality { stale, ..q.clone() });
        (
            Arc::new(VarValue {
                name: self.name.clone(),
                type_name: symbol.type_name.clone(),
                value: symbol.render(bits, text),
                bits,
                numeric: chart_value(symbol, bits),
                access: Some(self.access),
                input,
            }),
            true,
        )
    }
}

pub(super) struct SnapshotPublisher {
    pub(super) sequence: u64,
    words: Capture,
    text: Vec<Text>,
    inputs: Vec<Input>,
    samples: mpsc::Sender<Frame>,
    free: mpsc::Receiver<Frame>,
}

impl SnapshotPublisher {
    pub(super) fn new(
        state: &super::RunState,
        quality: &[IndexMap<u16, InputQuality>],
        debug: Arc<Vec<Arc<DebugInfo>>>,
        instances: &[String],
        bindings: &Bindings,
        health: &Arc<Vec<DeviceHealth>>,
        access: impl Fn(usize, &ia2_st::Symbol) -> VarAccess,
    ) -> std::io::Result<Self> {
        let output = state.snapshot_tx.clone();
        let run_id = state.retain.run_id().to_owned();
        let rows: HashMap<String, usize> = health
            .iter()
            .enumerate()
            .map(|(i, d)| (d.name.clone(), i))
            .collect();
        let layout = Arc::new(
            instances
                .iter()
                .zip(debug.iter())
                .map(|(name, meta)| super::SnapshotInstance {
                    instance: name.clone(),
                    count: meta.variables.len(),
                })
                .collect::<Vec<_>>(),
        );
        let mut inputs = Vec::new();
        let mut tags = Vec::new();
        let mut words = Capture::default();
        let mut text = Vec::new();
        for (unit, meta) in debug.iter().enumerate() {
            for (index, v) in meta.variables.iter().enumerate() {
                let input = quality[unit]
                    .get_full(&v.slot)
                    .map(|(quality_index, _, q)| {
                        inputs.push(Input {
                            unit,
                            quality_index,
                            device: rows.get(&q.device).copied(),
                        });
                        (inputs.len() - 1, q.clone())
                    });
                // Never copy a private field or a text handle into a raw
                // snapshot, even if it is adjacent to a public scalar.
                let string = if let Some(capacity) = v.text_capacity() {
                    text.push(Text {
                        unit,
                        index,
                        capacity,
                    });
                    Some(text.len() - 1)
                } else {
                    words.push(unit, v.slot, tags.len());
                    None
                };
                tags.push(Tag {
                    unit,
                    index,
                    name: bindings.snapshot_name(&instances[unit], &v.name),
                    input,
                    access: access(unit, v),
                    text: string,
                });
            }
        }
        // A raw frame waiting on its worker owns one buffer, just like
        // a frame being rendered. Let the queue use the entire pool even
        // when the worker has not been scheduled yet. Large projects use
        // the same smaller limit as their rendered broadcast window.
        let frames = state.snapshot_capacity.min(4);
        let (samples, mut rx) = mpsc::channel::<Frame>(frames);
        let (recycle, free) = mpsc::channel(frames);
        let text_buffers = || {
            text.iter()
                .map(|t| Vec::with_capacity(t.capacity))
                .collect::<Vec<_>>()
        };
        let mut old_text = text_buffers();
        for _ in 0..frames {
            let _ = recycle.try_send(Frame {
                sequence: 0,
                bits: words.buffer(tags.len()),
                text: text_buffers(),
                stale: vec![true; inputs.len()],
                health: health.clone(),
                timestamp_us: 0,
                scan_count: 0,
            });
        }
        // Long-lived formatting belongs off the adapter runtime. Closing
        // the two bounded channels ends this worker even during unwinding.
        std::thread::Builder::new()
            .name("ia2-snapshot".into())
            .spawn(move || {
                let mut previous: Option<Arc<VarSnapshot>> = None;
                while let Some(mut frame) = rx.blocking_recv() {
                    let mut changes = previous
                        .as_ref()
                        .is_some_and(|last| last.sequence == frame.sequence.checked_sub(1))
                        .then(Vec::new);
                    let mut vars = Vec::with_capacity(tags.len());
                    for (i, tag) in tags.iter().enumerate() {
                        let symbol = &debug[tag.unit].variables[tag.index];
                        let (value, changed) =
                            tag.render(symbol, &frame, i, previous.as_deref(), &old_text);
                        vars.push(value);
                        if changed {
                            if let Some(indices) = &mut changes {
                                if indices.len() >= tags.len() / 2 {
                                    changes = None;
                                } else {
                                    indices.push(i as u32);
                                }
                            }
                        }
                    }
                    std::mem::swap(&mut frame.text, &mut old_text);
                    let sample = Arc::new(VarSnapshot {
                        run_id: Some(run_id.clone()),
                        sequence: Some(frame.sequence),
                        timestamp_us: frame.timestamp_us,
                        scan_count: frame.scan_count,
                        instances: Some(layout.clone()),
                        vars,
                        changes,
                        device_health: Some(frame.health.as_ref().clone()),
                    });
                    let _ = output.send(sample.clone());
                    previous = Some(sample);
                    if recycle.try_send(frame).is_err() {
                        break;
                    }
                }
            })?;
        Ok(Self {
            sequence: 0,
            words,
            text,
            inputs,
            samples,
            free,
        })
    }

    pub(super) fn publish(
        &mut self,
        dropped: &std::sync::atomic::AtomicU64,
        runnings: &[Vm],
        quality: &mut [IndexMap<u16, InputQuality>],
        health: &Arc<Vec<DeviceHealth>>,
        timestamp_us: u64,
        scan_count: u64,
    ) {
        // Link loss latches stale until an actual read, including while paused.
        for source in &self.inputs {
            let input = &mut quality[source.unit][source.quality_index];
            input.stale |= !source.device.is_some_and(|i| {
                let dev = &health[i];
                // Modbus output rejections do not invalidate a successful
                // read. Conversely, even one bad poll leaves an old image.
                dev.modbus.as_ref().map_or(dev.healthy, |diag| {
                    diag.connected && diag.poll_count != 0 && diag.consecutive_failures == 0
                })
            });
        }
        // A busy publisher loses an observation. Count that attempt too
        // so a later frame cannot falsely close a gap-free interval.
        self.sequence += 1;
        let Ok(permit) = self.samples.try_reserve() else {
            dropped.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            return;
        };
        let Some(mut frame) = super::receive_ready(&mut self.free) else {
            dropped.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            return;
        };
        frame.sequence = self.sequence;
        frame.health = health.clone();
        frame.timestamp_us = timestamp_us;
        frame.scan_count = scan_count;
        self.words
            .read(runnings, &mut frame.bits)
            .expect("completed scan, public cells");
        for (t, out) in self.text.iter().zip(&mut frame.text) {
            out.clear();
            out.extend_from_slice(
                runnings[t.unit]
                    .text_by_index(t.index)
                    .expect("public text cell"),
            );
        }
        for (source, stale) in self.inputs.iter().zip(&mut frame.stale) {
            *stale = quality[source.unit][source.quality_index].stale;
        }
        permit.send(frame);
    }
}
