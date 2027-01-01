//! heads/v4.py V4.4.7 (rev425). The motion mask is all zero, so that branch
//! is constant. Missing or masked audio contributes exactly zero. The head
//! runs without the wide-camera side net, driver-camera windows or map, as
//! upstream's JetLink path does (`side_answer=None`, `cabin=None`, `nav=None`).
use crate::{
    cells::{PastFrame, PastTable, Pose, CELLS, COMPONENTS, SPATIAL, WIDTH},
    math::{add_scaled, dot, softmax, Error, Linear, Norm, Weights},
    side::{FOV_DEG, TOKENS, YAW_DEG},
};
use std::sync::Arc;

pub const SLOTS: usize = 8;
pub const PAST: usize = 16;
pub const PAST_STRIDE: u64 = 2;
pub const LAMPS: usize = 165;
pub const MEMORY: usize = 6;
pub const MEMORY_WIDTH: usize = 72;
const GLIMPSES: usize = 8;
const LOOKS: usize = 4;
const SALIENCY: usize = 4;
const SEEN: usize = CELLS + TOKENS;
const SIDE_LEARNED: usize = 28;
const ROOT: usize = 96;
const SIGNAL: usize = 16;
const SCALE: [f32; 6] = [1., 5., 1., 2., 2., 10.];
pub const HORIZONS: usize = 10;

/// One moment of the drive, as `context::Context` builds it.
pub struct Observation<'a> {
    /// Lamp rows now and 0.5, 1 and 1.5 s back.
    pub lamps: &'a [f32],
    pub summary: &'a [f32],
    /// The normalised camera grid, `[32, 512]`.
    pub grid: &'a [f32],
    pub memory: &'a [f32],
    pub memory_valid: [bool; MEMORY],
    /// `[8, 128, 36]`.
    pub cells: &'a [f32],
    pub slot_valid: [bool; SLOTS],
    pub side: [Option<Arc<Vec<f32>>>; SLOTS],
    pub poses: [Pose; SLOTS],
    pub past: [Option<&'a PastFrame>; PAST],
}

#[derive(Clone, Debug, PartialEq)]
pub struct Output {
    /// Acceleration (m/s²), yaw rate (°/s), 2 x curvature (°/m), side (m),
    /// speed change (m/s), heading change (°).
    pub values: [f32; 6],
    /// At `HORIZONS` times: time (s), forward (m), right (m), speed (m/s),
    /// acceleration (m/s²), heading right (°). Speed and forward are relative
    /// to the present speed until `plan` adds it.
    plan: [[f32; 6]; HORIZONS],
    /// Left and right blinker on, now and 2, 4 ... 10 s ahead.
    pub blinkers: [[f32; 2]; 6],
    pub scene: Option<Scene>,
    /// V4.4.7 weights carry `plan_own_speed`: the plan holds real speeds and
    /// its forward distance follows from them (`distance_driven`).
    own_speed: bool,
}

/// V4 scene coordinates are only for rendering. Lead velocity is relative
/// to ego until publication, just like the plan's velocity.
#[derive(Clone, Debug, PartialEq)]
pub struct Scene {
    pub lane: [f32; 60],
    pub probability: [f32; 4],
    pub leads: [[f32; 25]; 3],
}
/// `heads.head.distance_driven`: x (m) at the horizons from speeds at 0 s and
/// the horizons along headings (°, 0 at 0 s), straight lines between points
/// of both, 8 steps between two points.
fn distance_driven(horizons: &[f64], speeds: &[f64], heading: &[f64]) -> Vec<f64> {
    let mut out = Vec::with_capacity(horizons.len());
    let (mut x, mut last_t) = (0., 0.);
    for k in 0..horizons.len() {
        let (h0, h1) = (
            if k == 0 {
                0.
            } else {
                heading[k - 1].to_radians()
            },
            heading[k].to_radians(),
        );
        let mut sum = 0.;
        for i in 0..8 {
            let u = (i as f64 + 0.5) / 8.;
            let s = speeds[k] * (1. - u) + speeds[k + 1] * u;
            let h = h0 * (1. - u) + h1 * u;
            sum += s * h.cos();
        }
        x += sum / 8. * (horizons[k] - last_t);
        last_t = horizons[k];
        out.push(x);
    }
    out
}
impl Output {
    #[must_use]
    pub fn plan(&self, speed: f32) -> [[f32; 6]; HORIZONS] {
        if !self.own_speed {
            return self
                .plan
                .map(|[t, x, y, v, a, heading]| [t, x + speed * t, y, v + speed, a, heading]);
        }
        // The plan holds the real speeds, and the speed now in the first x.
        // The measured speed only moves them.
        let horizons: [f64; HORIZONS] = std::array::from_fn(|i| f64::from(self.plan[i][0]));
        let first_x = f64::from(self.plan[0][1]);
        let speed = f64::from(speed);
        let mut speeds = [0f64; HORIZONS + 1];
        speeds[0] = speed;
        for i in 0..HORIZONS {
            speeds[i + 1] = f64::from(self.plan[i][3]) + speed - first_x;
        }
        let heading: [f64; HORIZONS] = std::array::from_fn(|i| f64::from(self.plan[i][5]));
        let xs = distance_driven(&horizons, &speeds, &heading);
        std::array::from_fn(|i| {
            let [t, _, y, _, a, h] = self.plan[i];
            [t, xs[i] as f32, y, speeds[i + 1] as f32, a, h]
        })
    }
}

/// An output branch: norm, SiLU layer, linear layer.
struct Branch(Norm, Linear, Linear);
impl Branch {
    fn load(w: &Weights, name: &str) -> Result<Self, Error> {
        Ok(Self(
            w.norm(&format!("{name}.0"))?,
            w.linear(&format!("{name}.1"))?,
            w.linear(&format!("{name}.3"))?,
        ))
    }
    fn apply(&self, x: &[f32]) -> Vec<f32> {
        self.2.apply(&self.1.silu(&self.0.apply(x)))
    }
}

/// `_recent`: the newest of four rows, and attention from it to all four.
struct Recent {
    embed: Linear,
    position: Vec<f32>,
    norm: Norm,
    qkv: Linear,
    mix: Linear,
    heads: usize,
}
impl Recent {
    fn load(w: &Weights, name: &str, heads: usize) -> Result<Self, Error> {
        Ok(Self {
            embed: w.linear(&format!("{name}.embed"))?,
            position: w.values(&format!("{name}.position"))?,
            norm: w.norm(&format!("{name}.norm"))?,
            qkv: w.linear(&format!("{name}.qkv"))?,
            mix: w.linear(&format!("{name}.mix"))?,
            heads,
        })
    }
    fn apply(&self, rows: &[f32]) -> Vec<f32> {
        let mut z = self.embed.apply(rows);
        z.iter_mut().zip(&self.position).for_each(|(z, p)| *z += p);
        let width = self.embed.out;
        let qkv = self.qkv.apply(&self.norm.apply(&z));
        let size = width / self.heads;
        let mut prior = vec![0.; width];
        for (head, prior) in prior.chunks_exact_mut(size).enumerate() {
            let part = |row: usize, which: usize| {
                &qkv[row * 3 * width + which * width + head * size..][..size]
            };
            let mut score: [f32; 4] =
                std::array::from_fn(|row| dot(part(0, 0), part(row, 1)) / (size as f32).sqrt());
            softmax(&mut score);
            for (row, score) in score.into_iter().enumerate() {
                add_scaled(prior, score, part(row, 2));
            }
        }
        let mut out = z[..width].to_vec();
        add_scaled(&mut out, 1., &self.mix.apply(&prior));
        out
    }
}

pub struct Head {
    audio: crate::audio::Reader,
    motion: Vec<f32>,
    signal: Recent,
    summary: Linear,
    request: (Norm, Linear),
    content: Linear,
    position: Linear,
    spatial: Linear,
    gridout: Linear,
    memory: [Linear; 3],
    side_cell: Linear,
    side_slot: Vec<f32>,
    read_score: Linear,
    read_where: Vec<f32>,
    read_out: (Norm, Linear),
    /// Width of the content read's [saliency heads + peak groups] input.
    read_width: usize,
    /// V4.4.7: the gas / steering requests read from the plan .25 s ahead.
    request_path: Option<Linear>,
    /// V4.4.7: weights carry `side_new.*`; this head runs without its answer
    /// (no wide-camera side net), so the slots hold main cells only.
    side_net: bool,
    plan_own_speed: bool,
    intent: [Linear; 2],
    branch: [[Linear; 3]; 2],
    query: (Norm, Linear),
    path: Linear,
    look: Linear,
    mix: Linear,
    plan: Branch,
    blinkers: Branch,
    lane: Branch,
    lead: Branch,
    lane_mean: [f32; 60],
    lane_std: [f32; 60],
    plan_mean: Vec<f32>,
    plan_std: Vec<f32>,
    horizons: [f32; HORIZONS],
    past: PastTable,
}

impl Head {
    pub fn load(w: &Weights) -> Result<Self, Error> {
        if w.fixed::<6>("scale")? != SCALE
            || w.values("ctx.past_count")? != [PAST as f32]
            || w.values("ctx.past_stride")? != [PAST_STRIDE as f32]
        {
            return Err(Error("weights are of another head"));
        }
        let branch = |i| -> Result<[Linear; 3], Error> {
            Ok([
                w.linear(&format!("branch.{i}.0"))?,
                w.linear(&format!("branch.{i}.2"))?,
                w.linear(&format!("read.{i}"))?,
            ])
        };
        Ok(Self {
            audio: crate::audio::Reader::load(w)?,
            motion: Recent::load(w, "motion", 3)?.apply(&[0.; 4 * 40]),
            signal: Recent::load(w, "signal", 2)?,
            summary: w.linear("summary.1")?,
            request: (w.norm("request.0")?, w.linear("request.1")?),
            content: w.linear("content")?,
            position: w.linear("position")?,
            spatial: w.linear("spatial.1")?,
            gridout: w.linear("gridout")?,
            memory: [
                w.linear("memoryk")?,
                w.linear("memoryv")?,
                w.linear("memoryout")?,
            ],
            side_cell: w.linear("side_cell")?,
            side_slot: w.values("side_slot")?,
            read_score: w.linear("read_score")?,
            read_where: w.values("read_where")?,
            read_out: (w.norm("read_out.0")?, w.linear("read_out.2")?),
            read_width: w.get("read_out.0.weight")?.shape[0],
            request_path: if w.get("request_path.weight").is_ok() {
                Some(w.linear("request_path")?)
            } else {
                None
            },
            side_net: w.get("side_new.root.weight").is_ok(),
            plan_own_speed: w.get("plan_own_speed").is_ok(),
            intent: [w.linear("intent.0")?, w.linear("intent.2")?],
            branch: [branch(0)?, branch(1)?],
            query: (w.norm("query.0")?, w.linear("query.1")?),
            path: w.linear("path")?,
            look: w.linear("look")?,
            mix: w.linear("mix.1")?,
            plan: Branch::load(w, "plan_head")?,
            blinkers: Branch::load(w, "blink_head")?,
            lane: Branch::load(w, "lane_head")?,
            lead: Branch::load(w, "lead_head")?,
            lane_mean: w.fixed("lane_mean")?,
            lane_std: w.fixed("lane_std")?,
            plan_mean: w.values("plan_mean")?,
            plan_std: w.values("plan_std")?,
            horizons: w.fixed("plan_horizons")?,
            past: PastTable::load(w)?,
        })
    }
    #[must_use]
    pub fn past(&self) -> &PastTable {
        &self.past
    }
    /// The side view's tokens as this head's cells, without the slot's term:
    /// done once per frame.
    #[must_use]
    pub fn side_cells(&self, tokens: &[f32]) -> Vec<f32> {
        self.side_cell.apply(tokens)
    }

    /// The newest and past grids, read with the request `ask`.
    fn glimpse(&self, ask: &[f32], input: &Observation) -> Vec<f32> {
        let content = self.content.apply(ask);
        let position = self.position.apply(ask);
        let mut read = Vec::with_capacity(GLIMPSES * SPATIAL);
        for (g, content) in content.chunks_exact(512).enumerate() {
            let position = &position[g * 32 * (1 + PAST)..][..32 * (1 + PAST)];
            let scale = 1. / 512f32.sqrt();
            let mut score = [f32::NEG_INFINITY; 32 * (1 + PAST)];
            for (score, grid) in score.iter_mut().zip(input.grid.chunks_exact(512)) {
                *score = dot(content, grid) * scale;
            }
            let components: Vec<f32> = self
                .past
                .back
                .chunks_exact(512)
                .map(|row| dot(content, row))
                .collect();
            let offset = dot(content, &self.past.offset);
            for (score, past) in score[32..].chunks_exact_mut(32).zip(&input.past) {
                let Some(past) = past else { continue };
                for (score, token) in score.iter_mut().zip(past.tokens.chunks_exact(COMPONENTS)) {
                    *score = (dot(&components, token) + offset) * scale;
                }
            }
            score.iter_mut().zip(position).for_each(|(s, p)| *s += p);
            softmax(&mut score);
            let mut newest = [0.; 512];
            for (score, grid) in score.iter().zip(input.grid.chunks_exact(512)) {
                add_scaled(&mut newest, *score, grid);
            }
            let mut spatial = self.spatial.apply(&newest);
            for (score, past) in score[32..].chunks_exact(32).zip(&input.past) {
                let Some(past) = past else { continue };
                for (score, values) in score.iter().zip(past.spatial.chunks_exact(SPATIAL)) {
                    add_scaled(&mut spatial, *score, values);
                }
            }
            read.extend(spatial);
        }
        self.gridout.apply(&read)
    }

    fn remember(&self, ask: &[f32], input: &Observation) -> Vec<f32> {
        let [key, value, out] = &self.memory;
        let keys = key.apply(input.memory);
        let values = value.apply(input.memory);
        // The last entry is a null memory of score and value zero.
        let mut score = [0.; MEMORY + 1];
        for (i, (score, key)) in score.iter_mut().zip(keys.chunks_exact(key.out)).enumerate() {
            *score = if input.memory_valid[i] {
                dot(ask, key) / (key.len() as f32).sqrt()
            } else {
                f32::NEG_INFINITY
            };
        }
        softmax(&mut score);
        let mut read = vec![0.; value.out];
        for (score, value) in score.iter().zip(values.chunks_exact(value.out)) {
            add_scaled(&mut read, *score, value);
        }
        out.apply(&read)
    }

    fn decode(&self, root: &[f32], signal: &[f32]) -> (Vec<f32>, [f32; 6]) {
        let pair = [root, signal].concat();
        let mut intent = self.intent[1].apply(&self.intent[0].silu(&pair));
        add_scaled(&mut intent, 1., signal);
        let features = [root, &intent[..]].concat();
        let mut out = [0.; 6];
        for (out, [first, second, read]) in out.chunks_exact_mut(3).zip(&self.branch) {
            let mut branch = second.apply(&first.silu(&features));
            add_scaled(&mut branch, 1., root);
            out.copy_from_slice(&read.apply(&branch));
        }
        (features, out)
    }

    /// The slots' camera cells, with the side view's after them when any slot
    /// has it, and which of them may be read.
    fn all_cells(&self, input: &Observation) -> (Vec<f32>, usize, Vec<bool>) {
        // V4.4.7 weights have the side net of their own (side_new.*); without
        // its answer the head reads no side cells, main cells only.
        let side = !self.side_net && input.side.iter().any(Option::is_some);
        let per = if side { SEEN } else { CELLS };
        let mut cells = vec![0.; SLOTS * per * WIDTH];
        let mut open = vec![false; SLOTS * per];
        for slot in 0..SLOTS {
            let cells = &mut cells[slot * per * WIDTH..][..per * WIDTH];
            cells[..CELLS * WIDTH]
                .copy_from_slice(&input.cells[slot * CELLS * WIDTH..][..CELLS * WIDTH]);
            let open = &mut open[slot * per..][..per];
            open[..CELLS].fill(input.slot_valid[slot]);
            if !side {
                continue;
            }
            let Some(learned) = &input.side[slot] else {
                continue;
            };
            open[CELLS..].fill(input.slot_valid[slot]);
            let [dx, dy, yaw, age] = input.poses[slot];
            let term = &self.side_slot[slot * SIDE_LEARNED..][..SIDE_LEARNED];
            for (token, (cell, learned)) in cells[CELLS * WIDTH..]
                .chunks_exact_mut(WIDTH)
                .zip(learned.chunks_exact(SIDE_LEARNED))
                .enumerate()
            {
                for (cell, (l, t)) in cell.iter_mut().zip(learned.iter().zip(term)) {
                    *cell = l + t;
                }
                let across = (f64::from((token % 5) as u8) + 0.5) / 5. * FOV_DEG - FOV_DEG / 2.;
                let bearing = if token < TOKENS / 2 {
                    -(YAW_DEG + across)
                } else {
                    YAW_DEG + across
                };
                let bearing = bearing.to_radians() as f32 + yaw;
                cell[SIDE_LEARNED..].copy_from_slice(&[
                    dx / 40.,
                    dy / 15.,
                    (token % 25 / 5) as f32 / 2. - 1.,
                    bearing.sin() * 3.5,
                    bearing.cos(),
                    age.max(0.).ln_1p() / 3.,
                    yaw.sin(),
                    yaw.cos() - 1.,
                ]);
            }
        }
        (cells, per, open)
    }

    /// `content_read`: the strongest cells, so one car is not averaged away.
    fn strongest(&self, cells: &[f32], per: usize, open: &[bool]) -> Vec<f32> {
        let mut x = vec![0.; self.read_width];
        let stride = self.read_where.len() / (SALIENCY * SLOTS);
        let scores = self.read_score.apply(cells);
        for (head, seen) in x[..SALIENCY * WIDTH].chunks_exact_mut(WIDTH).enumerate() {
            let mut score: Vec<f32> = (0..SLOTS * per)
                .map(|cell| {
                    if !open[cell] {
                        return f32::NEG_INFINITY;
                    }
                    let place = self.read_where[(head * SLOTS + cell / per) * stride + cell % per];
                    (scores[cell * SALIENCY + head] + place) / 0.25
                })
                .collect();
            softmax(&mut score);
            for (score, cell) in score.iter().zip(cells.chunks_exact(WIDTH)) {
                add_scaled(seen, *score, cell);
            }
        }
        // The peak of each number over the newest two slots: ahead, left, right
        // (V4.2.7); V4.4.7 has five groups (also the driver camera's windows)
        // and this head runs without the side and cabin nets, so only the
        // ahead group is filled and the other four stay 0.
        let groups = if self.side_net { 1 } else { 3 };
        for (group, range) in [
            0..CELLS,
            CELLS..CELLS + TOKENS / 2,
            CELLS + TOKENS / 2..SEEN,
        ]
        .into_iter()
        .take(groups)
        .enumerate()
        {
            let mut peak = [f32::NEG_INFINITY; WIDTH];
            for cell in (0..2).flat_map(|slot| range.clone().map(move |cell| (slot, cell))) {
                let (slot, cell) = cell;
                if cell >= per || !open[slot * per + cell] {
                    continue;
                }
                for (peak, x) in peak.iter_mut().zip(&cells[(slot * per + cell) * WIDTH..]) {
                    *peak = peak.max(*x);
                }
            }
            let out = &mut x[(SALIENCY + group) * WIDTH..][..WIDTH];
            out.iter_mut()
                .zip(peak)
                .for_each(|(o, p)| *o = if p.is_finite() { p } else { 0. });
        }
        self.read_out.1.apply(&self.read_out.0.apply(&x))
    }

    fn scene(&self, features: &[f32]) -> Option<Scene> {
        let lanes = self.lane.apply(features);
        let lead = self.lead.apply(features);
        let lane: [f32; 60] = std::array::from_fn(|i| {
            let v = lanes[i] * self.lane_std[i] + self.lane_mean[i];
            if (20..40).contains(&i) || i >= 50 {
                v.exp()
            } else {
                v
            }
        });
        let probability = std::array::from_fn(|i| crate::math::sigmoid(lanes[60 + i]));
        let leads: [[f32; 25]; 3] = std::array::from_fn(|i| {
            std::array::from_fn(|k| {
                let x = lead[i * 25 + k];
                if k == 0 {
                    crate::math::sigmoid(x)
                } else {
                    x * [50., 5., 10., 3.][(k - 1) % 4]
                }
            })
        });
        lane.iter()
            .chain(&probability)
            .chain(leads.iter().flatten())
            .all(|x| x.is_finite())
            .then_some(Scene {
                lane,
                probability,
                leads,
            })
    }

    pub fn predict(&self, input: &Observation) -> Result<Output, Error> {
        self.predict_with_audio(input, None)
    }
    pub fn predict_with_audio(
        &self,
        input: &Observation,
        audio: Option<&crate::audio::Features>,
    ) -> Result<Output, Error> {
        if input.lamps.len() != 4 * LAMPS
            || input.summary.len() != 64
            || input.grid.len() != 32 * 512
            || input.memory.len() != MEMORY * MEMORY_WIDTH
            || input.cells.len() != SLOTS * CELLS * WIDTH
            || !input.slot_valid[0]
        {
            return Err(Error("observation shape"));
        }
        let mut root = self.motion.clone();
        add_scaled(&mut root, 0.18, &self.summary.apply(input.summary));
        let signal = self.signal.apply(input.lamps);
        let request = [&root[..], &signal[..]].concat();
        let ask = self.request.1.silu(&self.request.0.apply(&request));
        add_scaled(&mut root, 0.12, &self.glimpse(&ask, input));
        add_scaled(&mut root, 0.10, &self.remember(&ask, input));
        if let Some(features) = audio {
            add_scaled(&mut root, 0.10, &self.audio.read(&ask, features));
        }
        let (cells, per, open) = self.all_cells(input);
        add_scaled(&mut root, 1., &self.strongest(&cells, per, &open));
        debug_assert_eq!((root.len(), signal.len()), (ROOT, SIGNAL));
        let (mut features, mut out) = self.decode(&root, &signal);
        for _ in 0..2 {
            let mut query = self.query.1.silu(&self.query.0.apply(&features));
            add_scaled(&mut query, 1., &self.path.apply(&out));
            let rays = self.look.apply(&query);
            let mut view = vec![0.; LOOKS * WIDTH];
            for (ray, view) in rays.chunks_exact(WIDTH).zip(view.chunks_exact_mut(WIDTH)) {
                let mut score: Vec<f32> = cells
                    .chunks_exact(WIDTH)
                    .zip(&open)
                    .map(|(cell, open)| {
                        if *open {
                            dot(ray, cell) / 6.
                        } else {
                            f32::NEG_INFINITY
                        }
                    })
                    .collect();
                softmax(&mut score);
                for (score, cell) in score.iter().zip(cells.chunks_exact(WIDTH)) {
                    add_scaled(view, *score, cell);
                }
            }
            let mut looked = root.clone();
            add_scaled(&mut looked, 0.15, &self.mix.apply(&view));
            (features, out) = self.decode(&looked, &signal);
        }
        let plan = self.plan.apply(&features);
        if let Some(request) = &self.request_path {
            let request = request.apply(&plan);
            out[0] = request[0];
            out[1] = request[1];
        }
        let blinkers = self.blinkers.apply(&features);
        let values: [f32; 6] = std::array::from_fn(|i| out[i] * SCALE[i]);
        if !values
            .iter()
            .chain(&plan)
            .chain(&blinkers)
            .all(|x| x.is_finite())
        {
            return Err(Error("nonfinite forecast"));
        }
        Ok(Output {
            scene: self.scene(&features),
            own_speed: self.plan_own_speed,
            values,
            plan: std::array::from_fn(|t| {
                let [x, y, v, a, heading] = std::array::from_fn(|k| {
                    plan[t * 5 + k] * self.plan_std[t * 5 + k] + self.plan_mean[t * 5 + k]
                });
                [self.horizons[t], x, y, v, a, heading]
            }),
            blinkers: std::array::from_fn(|t| {
                std::array::from_fn(|side| crate::math::sigmoid(blinkers[t * 2 + side]))
            }),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn v447_weights_use_the_wider_read_and_request_path() {
        let w = Weights::embedded().unwrap();
        let head = Head::load(&w).unwrap();
        assert_eq!(crate::NAME, "V4.4.7");
        assert_eq!(head.read_width, 324, "4 saliency heads + 5 peak groups");
        assert_eq!(head.read_where.len(), SALIENCY * SLOTS * 343);
        assert!(head.side_net, "V4.4.7 carries side_new.* weights");
        assert!(head.plan_own_speed);
        let request = head.request_path.as_ref().expect("request_path weights");
        assert_eq!(request.out, 2);
        let out = request.apply(&vec![0.25; 80]);
        assert_eq!(out.len(), 2);
        assert!(out.iter().all(|x| x.is_finite()));
    }

    #[test]
    fn own_speed_plan_integrates_speeds_and_headings() {
        let horizons = [0.25f32, 0.5, 1., 1.5, 2., 3., 4., 6., 8., 10.];
        let speeds = [11.5f32, 11., 10.5, 10., 9.5, 9., 9., 9., 9., 9.];
        let headings = [0.0f32, 0.5, 1.5, 3., 5., 8., 10., 12., 13., 14.];
        let (speed, first_x) = (12f32, 1f32);
        let plan: [[f32; 6]; HORIZONS] = std::array::from_fn(|i| {
            [
                horizons[i],
                if i == 0 { first_x } else { 0. },
                0.,
                speeds[i] - speed + first_x,
                0.,
                headings[i],
            ]
        });
        let output = Output {
            values: [0.; 6],
            plan,
            blinkers: [[0.; 2]; 6],
            scene: None,
            own_speed: true,
        };
        let got = output.plan(speed);
        let want_x = [
            2.9375f32, 5.7499645, 11.124085, 16.24501, 21.107943, 30.297691, 39.186443, 56.85485,
            74.427956, 91.9304,
        ];
        for i in 0..HORIZONS {
            assert!((got[i][1] - want_x[i]).abs() < 1e-4, "{i}: {}", got[i][1]);
            assert!((got[i][3] - speeds[i]).abs() < 1e-5, "{i}: {}", got[i][3]);
            assert_eq!(got[i][0], horizons[i]);
            assert_eq!(got[i][5], headings[i]);
        }
    }

    #[test]
    fn older_plan_adds_the_measured_speed() {
        let plan: [[f32; 6]; HORIZONS] =
            std::array::from_fn(|i| [i as f32 + 0.25, 2., 0., 1., 0., 0.]);
        let output = Output {
            values: [0.; 6],
            plan,
            blinkers: [[0.; 2]; 6],
            scene: None,
            own_speed: false,
        };
        let got = output.plan(10.);
        assert_eq!(got[0], [0.25, 2. + 2.5, 0., 11., 0., 0.]);
        assert_eq!(got[9][3], 11.);
    }
}
