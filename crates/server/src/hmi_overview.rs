//! Deterministic, editable HMI generation. Keep every signal in its
//! PROGRAM instance, and keep the command separate from feedback.

use crate::error::ApiError;
use ironplc_bridge::VariableInfo;
use project::{
    Direction, HmiAction, HmiBinding, HmiDoc, HmiNode, HmiNodeKind as Kind, HmiSeries,
    HmiShapeKind as Shape, HmiTextStyle as TextStyle, Mapping, ProjectStore,
};
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap, HashSet};

const PAD: i32 = 24;
const GAP: i32 = 16;
const WIDTH: i32 = 1280 - 2 * PAD;
const COL: i32 = (WIDTH - 2 * GAP) / 3;
const ROW: i32 = 36;

type Props = BTreeMap<String, Value>;

fn is_alarmish(name: &str) -> bool {
    let n = name.to_ascii_lowercase();
    n.ends_with("_hh")
        || n.ends_with("_ll")
        || n.ends_with("_alm")
        || n.ends_with("_trip")
        || n.contains("fault")
        || n.contains("alarm")
}

fn is_setpointish(name: &str) -> bool {
    let n = name.to_ascii_lowercase();
    n.ends_with("_sp") || n.ends_with("_setpoint") || n == "setpoint"
}

fn numericish(type_name: &str) -> bool {
    matches!(
        type_name.to_ascii_uppercase().as_str(),
        "INT"
            | "DINT"
            | "SINT"
            | "LINT"
            | "UINT"
            | "UDINT"
            | "USINT"
            | "ULINT"
            | "REAL"
            | "LREAL"
            | "WORD"
            | "DWORD"
            | "TIME"
    )
}

fn command(name: &str) -> bool {
    let n = name.to_ascii_lowercase();
    n.ends_with("_cmd")
        || n.ends_with("_en")
        || n.ends_with("_enable")
        || n.starts_with("cmd_")
        || matches!(n.as_str(), "start" | "stop" | "auto" | "manual" | "reset")
}

struct Tag<'a> {
    var: VariableInfo,
    binding: String,
    meta: Option<&'a Mapping>,
    writable: bool,
}

impl Tag<'_> {
    fn label(&self) -> String {
        self.meta
            .and_then(|m| m.description.clone())
            .unwrap_or_else(|| self.binding.clone())
    }

    fn unit(&self) -> Option<String> {
        self.meta.and_then(|m| m.unit.clone()).or_else(|| {
            self.var
                .name
                .to_ascii_lowercase()
                .ends_with("_pct")
                .then(|| "%".into())
        })
    }

    fn write_control(&self) -> bool {
        self.writable
            && !is_alarmish(&self.var.name)
            && if self.boolean() {
                command(&self.var.name)
            } else {
                is_setpointish(&self.var.name)
            }
    }

    fn range(&self) -> Option<(f64, f64)> {
        if let Some((lo, hi)) = self.meta.and_then(|m| m.min.zip(m.max)) {
            return (hi > lo && (hi - lo).is_finite()).then_some((lo, hi));
        }
        // A percentage has a conventional display span. Other unscaled
        // tags are numeric only. No display span is an alarm threshold.
        (self.unit().as_deref() == Some("%")).then_some((0., 100.))
    }

    fn boolean(&self) -> bool {
        self.var.type_name.eq_ignore_ascii_case("BOOL")
    }
}

struct Program<'a> {
    slug: String,
    instance: String,
    tags: Vec<Tag<'a>>,
}

/// Program names and file slugs can differ. Instance names, including
/// their spelling, must match the runtime for multi-program snapshots.
fn programs<'a>(
    store: &ProjectStore,
    mappings: &'a [Mapping],
) -> Result<Vec<Program<'a>>, ApiError> {
    let tasks = store.read_tasks()?.unwrap_or_default();
    let mut counts = HashMap::new();
    let mut instances = HashSet::new();
    let mut aliases = HashMap::new();
    let mut programs = vec![];
    for pou in store.read_pous()? {
        if project::is_library_slug(&pou.path) {
            continue;
        }
        let declarations = if pou.language == project::PouLanguage::St {
            ironplc_bridge::extract_program_variables(&pou.source)
        } else {
            ironplc_bridge::extract_pou_declarations(&pou.source, pou.language)
                .into_iter()
                .filter(|d| d.type_ == project::PouType::Program)
                .map(|d| {
                    (
                        d.name,
                        ironplc_bridge::extract_symbols(&pou.source, pou.language),
                    )
                })
                .collect()
        };
        for (name, vars) in declarations {
            let mut scheduled: Vec<_> = tasks
                .programs
                .iter()
                .filter(|pi| pi.program.eq_ignore_ascii_case(&name))
                .map(|pi| pi.instance.clone())
                .collect();
            // Programs can also be run in isolation before they are scheduled.
            if scheduled.is_empty() {
                scheduled.push(name);
            } else if scheduled.len() == 1 {
                aliases.insert(name.to_ascii_lowercase(), scheduled[0].to_ascii_lowercase());
            }
            for instance in scheduled {
                instances.insert(instance.to_ascii_lowercase());
                let tags = vars
                    .iter()
                    .filter(|v| {
                        v.direction != "fb_instance"
                            && (v.type_name.eq_ignore_ascii_case("BOOL")
                                || numericish(&v.type_name))
                    })
                    .map(|v| {
                        *counts.entry(v.name.clone()).or_insert(0) += 1;
                        Tag {
                            var: v.clone(),
                            binding: v.name.clone(),
                            meta: None,
                            writable: matches!(
                                v.direction.as_str(),
                                "local" | "internal" | "output" | "in_out"
                            ),
                        }
                    })
                    .collect::<Vec<_>>();
                if !tags.is_empty() {
                    programs.push(Program {
                        slug: pou.path.replace('/', "_"),
                        instance,
                        tags,
                    });
                }
            }
        }
    }

    // Index once. Even if a variable also feeds output channels, one
    // input mapping is enough to forbid a generated write control.
    let mut index = HashMap::new();
    for m in mappings {
        let app = m.application.to_ascii_lowercase();
        let key = (
            if instances.contains(&app) {
                app
            } else {
                aliases.get(&app).cloned().unwrap_or_default()
            },
            m.variable.as_str(),
        );
        let entry = index.entry(key).or_insert(m);
        if m.direction == Direction::Input {
            *entry = m;
        }
    }
    for p in &mut programs {
        for t in &mut p.tags {
            let name = t.var.name.as_str();
            let shared = counts[name] > 1;
            if shared {
                t.binding = format!("{}.{name}", p.instance);
            }
            let exact = index.get(&(p.instance.to_ascii_lowercase(), name)).copied();
            let fallback = index.get(&(String::new(), name)).copied();
            t.meta = exact.or_else(|| fallback.filter(|_| !shared));
            t.writable &= !exact
                .into_iter()
                .chain(fallback)
                .any(|m| m.direction == Direction::Input);
        }
    }
    Ok(programs)
}

#[derive(Default)]
struct Canvas {
    nodes: Vec<HmiNode>,
    ids: HashSet<String>,
    suffixes: HashMap<String, usize>,
}

impl Canvas {
    fn add(&mut self, base: String, kind: Kind, [x, y, w, h]: [i32; 4]) -> &mut HmiNode {
        let mut id = base.clone();
        while !self.ids.insert(id.clone()) {
            let n = self.suffixes.entry(base.clone()).or_insert(1);
            *n += 1;
            id = format!("{base}_{n}");
        }
        self.nodes.push(HmiNode {
            id,
            kind,
            x,
            y,
            w,
            h,
            bind: BTreeMap::new(),
            action: BTreeMap::new(),
        });
        self.nodes.last_mut().unwrap()
    }

    fn panel(&mut self, id: String, rect: [i32; 4]) {
        self.add(
            id,
            Kind::Shape {
                shape: Shape::Rect,
                points: vec![],
                props: Props::from([
                    ("fill".into(), json!("var(--hmi-surface)")),
                    ("stroke".into(), json!("var(--hmi-faint)")),
                    ("rx".into(), json!(5)),
                ]),
            },
            rect,
        );
    }

    fn heading(&mut self, id: String, text: String, x: i32, y: i32, w: i32, diagram: bool) {
        let mut props = Props::new();
        if diagram {
            props.insert("geometry".into(), json!(true));
        }
        self.add(
            id,
            Kind::Text {
                text,
                style: TextStyle::Section,
                props,
            },
            [x, y, w, 18],
        );
    }

    fn rule(&mut self, x: i32, y: i32, w: i32, h: i32) {
        self.add(
            format!("rule_{x}_{y}"),
            Kind::Shape {
                shape: Shape::Line,
                points: vec![[0, 0], [w, h]],
                props: Props::from([
                    ("stroke".into(), json!("var(--hmi-faint)")),
                    ("stroke_width".into(), json!(1)),
                ]),
            },
            [x, y, w.max(1), h.max(1)],
        );
    }

    fn symbol(&mut self, id: String, symbol: &str, props: Props, rect: [i32; 4]) -> &mut HmiNode {
        self.add(
            id,
            Kind::Symbol {
                symbol: symbol.into(),
                props,
            },
            rect,
        )
    }

    fn indicator(
        &mut self,
        id: String,
        label: String,
        binding: &str,
        alarm: bool,
        rect: [i32; 4],
        diagram: bool,
    ) {
        let node = self.symbol(
            id,
            "indicator",
            Props::from([
                ("label".into(), json!(label)),
                ("state_text".into(), json!(!alarm)),
                ("geometry".into(), json!(diagram)),
            ]),
            rect,
        );
        node.bind.insert(
            if alarm { "alarm" } else { "on" }.into(),
            HmiBinding::Var(binding.into()),
        );
    }
}

fn equipment(name: &str) -> Option<&'static str> {
    if name.contains("pump") || name.starts_with("pmp") || name.starts_with("p_") {
        Some("pump")
    } else if name.contains("valve")
        || name.starts_with("yv")
        || name.starts_with("xv")
        || name.contains("solenoid")
    {
        Some("valve")
    } else if name.contains("fan") || name.contains("blower") {
        Some("fan")
    } else if name.contains("conveyor") || name.contains("belt") {
        Some("conveyor")
    } else if ["motor", "agitator", "mixer", "drive"]
        .iter()
        .any(|s| name.contains(s))
    {
        Some("motor")
    } else {
        None
    }
}

struct Machine<'a> {
    symbol: &'static str,
    cmd: Option<&'a Tag<'a>>,
    state: Option<&'a Tag<'a>>,
    alarm: Option<&'a Tag<'a>>,
}

struct Meter<'a> {
    pv: &'a Tag<'a>,
    sp: Option<&'a Tag<'a>>,
    alarm: Option<&'a Tag<'a>>,
}

#[derive(Default)]
struct Overview<'a> {
    machines: Vec<Machine<'a>>,
    tanks: Vec<Meter<'a>>,
    meters: Vec<Meter<'a>>,
}

fn strip_signal_suffix<'a>(name: &'a str, suffixes: &[&str]) -> &'a str {
    suffixes
        .iter()
        .find_map(|s| name.strip_suffix(s))
        .filter(|s| !s.is_empty())
        .unwrap_or(name)
}

impl<'a> Overview<'a> {
    fn collect(&mut self, p: &'a Program<'a>) {
        let by_name: HashMap<_, _> = p
            .tags
            .iter()
            .map(|t| (t.var.name.to_ascii_lowercase(), t))
            .collect();
        let alarm = |stem: &str| {
            ["_fault", "_trip", "_alarm", "_alm", "_hh", "_ll"]
                .into_iter()
                .find_map(|suffix| {
                    by_name
                        .get(&format!("{stem}{suffix}"))
                        .copied()
                        .filter(|t| t.boolean())
                })
        };
        let mut grouped = HashMap::new();
        for t in &p.tags {
            let n = t.var.name.to_ascii_lowercase();
            if is_alarmish(&n) || is_setpointish(&n) || n.starts_with("__") {
                continue;
            }
            if t.boolean() {
                let Some(symbol) = equipment(&n) else {
                    continue;
                };
                let stem = strip_signal_suffix(
                    n.strip_prefix("cmd_").unwrap_or(&n),
                    &[
                        "_cmd", "_en", "_enable", "_running", "_run", "_open", "_fb", "_on",
                    ],
                );
                // Never interpret a close request or a permissive as
                // open/running. Ambiguous bits remain in the tag list.
                let cmd = command(&n) || t.meta.is_some_and(|m| m.direction == Direction::Output);
                if !cmd
                    && (n.ends_with("_closed")
                        || n.ends_with("_off")
                        || n.ends_with("_stop")
                        || n.ends_with("_ready")
                        || n.ends_with("_ok")
                        || n.ends_with("_permit"))
                {
                    continue;
                }
                let ix = *grouped.entry((symbol, stem.to_owned())).or_insert_with(|| {
                    self.machines.push(Machine {
                        symbol,
                        cmd: None,
                        state: None,
                        alarm: alarm(stem),
                    });
                    self.machines.len() - 1
                });
                let machine = &mut self.machines[ix];
                if cmd {
                    if machine.cmd.is_none() || n.ends_with("_cmd") {
                        machine.cmd = Some(t);
                    }
                } else if machine.state.is_none() || n.ends_with("_fb") {
                    machine.state = Some(t);
                }
                continue;
            }
            if ["_min", "_max", "_kp", "_ki", "_kd", "_cmd", "_mv"]
                .iter()
                .any(|s| n.ends_with(s))
            {
                continue;
            }
            let stem = strip_signal_suffix(
                &n,
                &[
                    "_pv", "_fb", "_act", "_meas", "_val", "_pct", "_c", "_f", "_k", "_bar",
                    "_psi", "_rpm", "_hz", "_mm", "_lpm", "_m3h", "_deg",
                ],
            );
            let sp = by_name
                .get(&format!("{n}_sp"))
                .or_else(|| by_name.get(&format!("{stem}_sp")))
                .copied()
                .filter(|s| {
                    !s.boolean() && !matches!((t.unit(),s.unit()),(Some(a),Some(b)) if a!=b)
                });
            let meter = Meter {
                pv: t,
                sp,
                alarm: alarm(&n).or_else(|| alarm(stem)),
            };
            if n.contains("level") && !n.contains("valve") && !n.contains("pump") {
                self.tanks.push(meter);
            } else if sp.is_some() || t.range().is_some() {
                self.meters.push(meter);
            }
        }
    }
}

impl Canvas {
    /// One signal connector per tag. It lights with that tag only. There
    /// is deliberately no inference of physical pipes between machines.
    fn signal(&mut self, t: &Tag, x: i32, center: i32, command: bool) {
        let points = if command {
            vec![[0, 6], [32, 6], [32, 18], [64, 18]]
        } else {
            vec![[0, 18], [32, 18], [32, 6], [64, 6]]
        };
        let id = format!("signal_{}", t.binding.replace('.', "_"));
        self.add(
            id,
            Kind::Shape {
                shape: Shape::Polyline,
                points,
                props: Props::from([
                    ("stroke_width".into(), json!(2.5)),
                    ("radius".into(), json!(6)),
                    ("arrow".into(), json!(true)),
                ]),
            },
            [x, center - 18, 64, 24],
        )
        .bind
        .insert("flow".into(), HmiBinding::Var(t.binding.clone()));
    }

    fn machine_rows(&mut self, rows: &[Machine], x: i32, top: i32, width: i32, body_h: i32) {
        let has_commands = rows.iter().any(|r| r.cmd.is_some());
        let axis = if has_commands { x + width / 2 } else { x + 80 };
        let right = axis + 116;
        if has_commands {
            self.heading(
                "hdr_commands".into(),
                "Command".into(),
                x,
                top,
                axis - x - 120,
                true,
            );
        }
        self.heading(
            "hdr_process_flow".into(),
            "Equipment".into(),
            axis - 36,
            top,
            92,
            true,
        );
        self.heading(
            "hdr_feedback".into(),
            "Feedback".into(),
            right,
            top,
            x + width - right,
            true,
        );
        let pitch = body_h / rows.len() as i32;
        for (i, r) in rows.iter().enumerate() {
            let cy = top + 32 + pitch * i as i32 + pitch / 2;
            let tag = r.state.or(r.cmd).expect("equipment has at least one tag");
            let id = format!("flow_{}_{}", r.symbol, tag.var.name.to_ascii_lowercase());
            let node = self.symbol(id, r.symbol, Props::new(), [axis - 34, cy - 28, 68, 56]);
            if let Some(t) = r.state {
                let key = if r.symbol == "valve" {
                    "open"
                } else {
                    "running"
                };
                node.bind
                    .insert(key.into(), HmiBinding::Var(t.binding.clone()));
            }
            if let Some(t) = r.alarm {
                node.bind
                    .insert("fault".into(), HmiBinding::Var(t.binding.clone()));
            }
            if let Some(t) = r.cmd {
                self.indicator(
                    format!("cmd_{i}"),
                    t.label(),
                    &t.binding,
                    false,
                    [x, cy - 25, axis - x - 116, 26],
                    true,
                );
                self.signal(t, axis - 104, cy, true);
            }
            if let Some(t) = r.state {
                self.signal(t, axis + 40, cy, false);
                self.indicator(
                    format!("fb_{i}"),
                    t.label(),
                    &t.binding,
                    false,
                    [right, cy - 25, x + width - right, 26],
                    true,
                );
            }
        }
    }

    fn overview(&mut self, programs: &[Program], y: i32) -> i32 {
        let mut plan = Overview::default();
        for p in programs {
            plan.collect(p);
        }
        let rows = &plan.machines[..plan.machines.len().min(4)];
        let tank = plan.tanks.first();
        let meters = plan
            .tanks
            .iter()
            .enumerate()
            .filter(|(i, t)| *i > 0 || t.sp.is_some())
            .map(|(_, t)| t)
            .chain(plan.meters.iter())
            .take(3)
            .collect::<Vec<_>>();
        if rows.is_empty() && tank.is_none() && meters.is_empty() {
            return y;
        }
        let across = rows.is_empty() && tank.is_none() && meters.len() > 1;
        let body_h = (rows.len() as i32 * 68)
            .max(if across { 84 } else { meters.len() as i32 * 84 })
            .max(if tank.is_some() { 180 } else { 92 });
        let height = body_h + 64;
        self.panel("card_process_flow".into(), [PAD, y, WIDTH, height]);
        let left = PAD + 24;
        let right = PAD + WIDTH - 24;
        let top = y + 16;
        self.rule(left, top + 24, right - left, 0);
        let meter_w = if meters.is_empty() {
            0
        } else if rows.is_empty() {
            if tank.is_none() {
                right - left
            } else {
                right - left - 360
            }
        } else {
            360
        };
        let tank_w = if tank.is_none() {
            0
        } else if !rows.is_empty() && !meters.is_empty() {
            200
        } else {
            360
        };
        let mut x = left;
        if !rows.is_empty() {
            let w = right - left - tank_w - meter_w;
            self.machine_rows(rows, x, top, w, body_h);
            x += w;
        }
        if let Some(level) = tank {
            let w = if meters.is_empty() { right - x } else { tank_w };
            let (tw, th) = (112, (body_h - 12).min(196));
            let cx = x + w / 2;
            self.heading("hdr_level".into(), "Level".into(), cx - 18, top, 90, true);
            if x > left {
                self.rule(x + 12, top, 0, body_h + 28);
            }
            let mut props = Props::from([
                ("label".into(), json!(level.pv.label())),
                ("unit".into(), json!(level.pv.unit().unwrap_or_default())),
            ]);
            if let Some((min, max)) = level.pv.range() {
                props.insert("min".into(), json!(min));
                props.insert("max".into(), json!(max));
            } else {
                props.insert("scaled".into(), json!(false));
            }
            let id = format!("flow_tank_{}", level.pv.var.name.to_ascii_lowercase());
            let node = self.symbol(
                id,
                "tank",
                props,
                [cx - tw / 2, top + 32 + (body_h - th) / 2, tw, th],
            );
            node.bind
                .insert("value".into(), HmiBinding::Var(level.pv.binding.clone()));
            if let Some(t) = level.alarm {
                node.bind
                    .insert("alarm".into(), HmiBinding::Var(t.binding.clone()));
            }
            x += w;
        }
        if !meters.is_empty() {
            if x > left {
                self.rule(x - 4, top, 0, body_h + 28);
                x += 16;
            }
            self.heading(
                "hdr_meters".into(),
                "Process values".into(),
                x,
                top,
                right - x,
                true,
            );
            let pitch = if across {
                body_h
            } else {
                body_h / meters.len() as i32
            };
            let span = if across {
                (right - x + 32) / meters.len() as i32 - 32
            } else {
                right - x
            };
            for (i, meter) in meters.iter().enumerate() {
                let t = meter.pv;
                let mut props = Props::from([
                    ("label".into(), json!(t.label())),
                    ("unit".into(), json!(t.unit())),
                    ("orientation".into(), json!("h")),
                ]);
                if let Some((min, max)) = t.range() {
                    props.insert("min".into(), json!(min));
                    props.insert("max".into(), json!(max));
                }
                let id = format!("kpi_{}", t.binding.replace('.', "_").to_ascii_lowercase());
                let cy = top + 32 + if across { 0 } else { pitch * i as i32 } + pitch / 2;
                let meter_x = if across {
                    x + i as i32 * (span + 32)
                } else {
                    x
                };
                let node = self.symbol(id, "analog", props, [meter_x, cy - 36, span, 72]);
                node.bind
                    .insert("value".into(), HmiBinding::Var(t.binding.clone()));
                if let Some(sp) = meter.sp {
                    node.bind
                        .insert("sp".into(), HmiBinding::Var(sp.binding.clone()));
                }
            }
        }
        y + height + GAP
    }

    fn program_row(&mut self, id: String, tag: &Tag, rect: [i32; 4]) {
        let label = tag.label();
        let binding = tag.binding.clone();
        if tag.boolean() {
            if tag.write_control() {
                let node = self.symbol(
                    id,
                    "switch",
                    Props::from([("label".into(), json!(label))]),
                    rect,
                );
                node.bind
                    .insert("on".into(), HmiBinding::Var(binding.clone()));
                node.action.insert(
                    "tap".into(),
                    HmiAction::Toggle {
                        variable: binding,
                        confirm: true,
                    },
                );
            } else {
                self.indicator(id, label, &binding, is_alarmish(&tag.var.name), rect, false);
            }
        } else if tag.write_control() {
            let node = self.add(
                id,
                Kind::Input {
                    label: Some(label),
                    unit: tag.unit(),
                },
                rect,
            );
            node.bind
                .insert("value".into(), HmiBinding::Var(binding.clone()));
            node.action.insert(
                "commit".into(),
                HmiAction::SetValue {
                    variable: binding,
                    min: tag.meta.and_then(|m| m.min),
                    max: tag.meta.and_then(|m| m.max),
                    confirm: true,
                },
            );
        } else {
            self.add(
                id,
                Kind::Value {
                    label: Some(label),
                    unit: tag.unit(),
                },
                rect,
            )
            .bind
            .insert("value".into(), HmiBinding::Var(binding));
        }
    }

    fn card(&mut self, id: &str, title: String, columns: &mut [i32; 3], rows: usize) -> [i32; 2] {
        let col = (0..3).min_by_key(|&i| columns[i]).unwrap();
        let x = PAD + col as i32 * (COL + GAP);
        let y = columns[col];
        let height = 52 + rows as i32 * ROW;
        self.panel(format!("card_{id}"), [x, y, COL, height]);
        self.heading(format!("sec_{id}"), title, x + 16, y + 14, COL - 32, false);
        self.rule(x + 16, y + 36, COL - 32, 0);
        columns[col] += height + GAP;
        [x + 16, y + 44]
    }
}

pub(super) fn build_generated(store: &ProjectStore, title: &str) -> Result<HmiDoc, ApiError> {
    let mut doc = project::hmi::empty_hmi(title);
    let mut canvas = Canvas::default();
    canvas.add("alarms".into(), Kind::Alarmbar {}, [PAD, 16, WIDTH, 32]);
    let iomap = store.read_iomap()?;
    let programs = programs(store, &iomap.mappings)?;
    let top = canvas.overview(&programs, 64);
    let mut columns = [top; 3];

    let mut devices = BTreeMap::new();
    for m in &iomap.mappings {
        devices
            .entry(m.device.as_str())
            .or_insert_with(Vec::new)
            .push(m);
    }
    let mut by_name = HashMap::new();
    let mut trend = vec![];
    for p in &programs {
        for t in &p.tags {
            by_name.insert(
                (p.instance.to_ascii_lowercase(), t.var.name.as_str()),
                (p.instance.as_str(), t),
            );
            if !t.boolean() && !is_setpointish(&t.var.name) && trend.len() < 3 {
                trend.push(HmiSeries {
                    variable: t.binding.clone(),
                    label: Some(t.label()),
                });
            }
        }
        // A single program can fill the available width. Use larger
        // groups when there are also device and other PROGRAM cards.
        let lanes = if programs.len() == 1 {
            3usize.saturating_sub(devices.len()).max(1)
        } else {
            1
        };
        // Make setpoints and commands easy to find on the common
        // single-program screen. Keep declaration order inside each group.
        if lanes == 3 {
            let mut groups = [Vec::new(), Vec::new(), Vec::new()];
            for t in &p.tags {
                let index = if t.write_control() {
                    0
                } else if t.boolean() {
                    1
                } else {
                    2
                };
                groups[index].push(t);
            }
            let largest = groups.iter().map(Vec::len).max().unwrap_or(0);
            if groups.iter().all(|g| !g.is_empty())
                && largest <= p.tags.len().div_ceil(lanes) + 1
                && largest <= 14
            {
                for (group, label) in groups
                    .into_iter()
                    .zip(["Controls", "Status", "Measurements"])
                {
                    let [x, y] = canvas.card(
                        &p.slug,
                        format!("{} · {label}", p.instance),
                        &mut columns,
                        largest,
                    );
                    for (j, t) in group.into_iter().enumerate() {
                        canvas.program_row(
                            format!("{}_{}", p.slug, t.var.name.to_ascii_lowercase()),
                            t,
                            [x, y + j as i32 * ROW, COL - 32, 28],
                        );
                    }
                }
                continue;
            }
        }
        let chunk = p.tags.len().div_ceil(lanes).clamp(1, 14);
        for (i, group) in p.tags.chunks(chunk).enumerate() {
            let start = i * chunk;
            let title = if group.len() == p.tags.len() {
                p.instance.clone()
            } else {
                format!(
                    "{}   ·   {}–{} / {}",
                    p.instance,
                    start + 1,
                    start + group.len(),
                    p.tags.len()
                )
            };
            let [x, y] = canvas.card(&p.slug, title, &mut columns, group.len());
            for (j, t) in group.iter().enumerate() {
                canvas.program_row(
                    format!("{}_{}", p.slug, t.var.name.to_ascii_lowercase()),
                    t,
                    [x, y + j as i32 * ROW, COL - 32, 28],
                );
            }
        }
    }

    if !devices.is_empty() {
        for device in store.list_devices()? {
            let Some(mappings) = devices.get(device.name.as_str()) else {
                continue;
            };
            for rows in mappings.chunks(14) {
                let title = format!("{} · {:?}", device.name, device.config.protocol());
                let [x, y] = canvas.card(
                    &format!("dev_{}", device.name),
                    title,
                    &mut columns,
                    rows.len(),
                );
                for (i, m) in rows.iter().enumerate() {
                    let tag =
                        by_name.get(&(m.application.to_ascii_lowercase(), m.variable.as_str()));
                    let application = tag.map(|(instance, _)| *instance).unwrap_or(&m.application);
                    let binding = if application.is_empty() {
                        m.variable.clone()
                    } else {
                        format!("{application}.{}", m.variable)
                    };
                    let label = m.description.clone().unwrap_or_else(|| {
                        let direction = if m.direction == Direction::Input {
                            "←"
                        } else {
                            "→"
                        };
                        format!("{} {direction} {}", m.variable, m.channel)
                    });
                    let id = format!("dev_{}_{}", device.name, m.variable.to_ascii_lowercase());
                    let rect = [x, y + i as i32 * ROW, COL - 32, 28];
                    if tag.is_some_and(|(_, t)| t.boolean()) {
                        canvas.indicator(
                            id,
                            label,
                            &binding,
                            is_alarmish(&m.variable),
                            rect,
                            false,
                        );
                    } else {
                        canvas
                            .add(
                                id,
                                Kind::Value {
                                    label: Some(label),
                                    unit: m.unit.clone(),
                                },
                                rect,
                            )
                            .bind
                            .insert("value".into(), HmiBinding::Var(binding));
                    }
                }
            }
        }
    }

    let mut y = columns.into_iter().max().unwrap_or(top);
    let alarms = !store.read_alarms()?.alarms.is_empty();
    let trend_w = if trend.is_empty() {
        0
    } else if alarms {
        2 * COL + GAP
    } else {
        WIDTH
    };
    if !trend.is_empty() {
        canvas.add(
            "trend_main".into(),
            Kind::Trend {
                series: trend,
                window_s: 300,
                shared_scale: None,
            },
            [PAD, y, trend_w, 220],
        );
    }
    if alarms {
        let offset = if trend_w == 0 { 0 } else { trend_w + GAP };
        canvas.add(
            "alarm_list".into(),
            Kind::Alarmlist { max_rows: 8 },
            [PAD + offset, y, WIDTH - offset, 220],
        );
    }
    if alarms || trend_w > 0 {
        y += 220 + GAP;
    }
    if let (Some(op), _) = store.read_operation_policy()? {
        canvas.add(
            format!("op_{}", op.id),
            Kind::Operation { group: op.id },
            [PAD, y, WIDTH, 260],
        );
        y += 260 + GAP;
    }
    doc.grid.h = (y + 8).max(320) as u32;
    if let Kind::Group { children, .. } = &mut doc.root.kind {
        *children = canvas.nodes;
    }
    Ok(doc)
}
