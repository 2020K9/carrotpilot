use super::*;
use crate::config::Config;
use openpilot_cereal::{
    car_capnp::{car_params, car_state::GearShifter},
    log_capnp::{event, x_y_z_t_data},
};
use std::{cell::Cell, path::Path};

struct Zero;
impl crate::parameters::Parameters for Zero {
    fn integer(&mut self, _: &'static str) -> Result<i32, Error> {
        Ok(0)
    }
    fn float(&mut self, _: &'static str) -> Result<f64, Error> {
        Ok(0.)
    }
    fn text(&mut self, _: &'static str) -> Result<Option<String>, Error> {
        Ok(None)
    }
    fn boolean_or(&mut self, _: &'static str, default: bool) -> Result<bool, Error> {
        Ok(default)
    }
}

struct Now(Cell<f64>);
impl Clock for Now {
    fn monotonic(&self) -> f64 {
        self.0.get()
    }
    fn wall(&self) -> f64 {
        self.0.get()
    }
    fn thread_cpu(&self) -> f64 {
        0.
    }
}

#[derive(Default)]
struct Sent(Vec<&'static str>);
impl Output for Sent {
    fn send(&mut self, name: &'static str, _: &[u8]) -> Result<(), Error> {
        self.0.push(name);
        Ok(())
    }
    fn warning(&mut self, message: String) -> Result<(), Error> {
        panic!("{message}")
    }
    fn info(&mut self, _: String) -> Result<(), Error> {
        Ok(())
    }
}

/// Gear, standstill, openpilot on.
type Car = (GearShifter, bool, bool);
const PARK: Car = (GearShifter::Park, true, false);
const DRIVE: Car = (GearShifter::Drive, true, false);

struct Rig {
    planner: Planner,
    state: State,
    clock: Now,
}

impl Rig {
    fn new(artifact: &Path) -> Self {
        let mut message = capnp::message::Builder::new_default();
        let mut car = message.init_root::<car_params::Builder<'_>>();
        car.set_brand("hyundai");
        car.set_openpilot_longitudinal_control(true);
        car.set_wheelbase(2.9);
        car.set_center_to_front(1.3);
        car.set_mass(1900.);
        car.set_tire_stiffness_front(190_000.);
        car.set_tire_stiffness_rear(230_000.);
        let config = Config::decode(&capnp::serialize::write_message_to_words(&message)).unwrap();
        let planner = Planner::load(config, artifact, &mut Zero).unwrap();
        let state = State::new(&super::super::SERVICES, planner.options()).unwrap();
        Self {
            planner,
            state,
            clock: Now(Cell::new(100.)),
        }
    }

    /// One 20 Hz cycle; without a car only the model and the radar still speak.
    fn cycle(&mut self, car: Option<Car>) -> Vec<&'static str> {
        let now = self.clock.0.get() + 0.05;
        self.clock.0.set(now);
        let message = |fill: &dyn Fn(event::Builder<'_>)| {
            let mut message = capnp::message::Builder::new_default();
            let mut root = message.init_root::<event::Builder<'_>>();
            root.set_valid(true);
            root.set_log_mono_time((now * 1e9) as u64);
            fill(root);
            capnp::serialize::write_message_to_words(&message)
        };
        let mut messages = vec![
            message(&|root| drop(root.init_radar_state())),
            message(&|root| model(root.init_model_v2())),
        ];
        if let Some((gear, standstill, enabled)) = car {
            messages.extend([
                message(&|root| {
                    let mut car = root.init_car_state();
                    car.set_gear_shifter(gear);
                    car.set_standstill(standstill);
                    car.set_can_valid(true);
                }),
                message(&|root| root.init_selfdrive_state().set_enabled(enabled)),
                message(&|root| drop(root.init_controls_state())),
                message(&|root| drop(root.init_car_control())),
                message(&|root| drop(root.init_carrot_man())),
                message(&|root| drop(root.init_live_pose())),
                message(&|root| drop(root.init_live_parameters())),
            ]);
        }
        self.state.update(now, &messages).unwrap();
        let mut sent = Sent::default();
        self.planner
            .process(&self.state, &mut Zero, &self.clock, &mut sent)
            .unwrap();
        sent.0
    }

    fn stands(&self) -> bool {
        let (long, lat) = (&self.planner.longitudinal.mpc, &self.planner.lateral.mpc);
        long.x == [[0.; 3]; 13]
            && long.u == [[0.; 1]; 12]
            && long.speed == [0.; 13]
            && long.acceleration == [0.; 13]
            && long.jerk == [0.; 12]
            && long.previous_acceleration == [0.; 13]
            && (long.solution_status, long.times) == (0, [0.; 4])
            && lat.x == [[0.; 4]; 33]
            && lat.u == [[0.; 1]; 32]
            && (lat.status, lat.solve_time, lat.cost) == (0, 0., 0.)
    }

    /// The stand-in counts its solves in the cost and the times.
    fn solves(&self) -> [f64; 2] {
        [
            self.planner.longitudinal.mpc.times[0],
            self.planner.lateral.mpc.cost,
        ]
    }
}

fn model(mut model: openpilot_cereal::log_capnp::model_data_v2::Builder<'_>) {
    // A gentle left curve from standstill to 8 m/s.
    let fill = |mut row: x_y_z_t_data::Builder<'_>, x: &dyn Fn(f32) -> f32, y: f32| {
        for name in 0..4 {
            let mut list = match name {
                0 => row.reborrow().init_t(33),
                1 => row.reborrow().init_x(33),
                2 => row.reborrow().init_y(33),
                _ => row.reborrow().init_z(33),
            };
            for i in 0..33_u16 {
                let t = 10. * (f32::from(i) / 32.).powi(2);
                let value = match name {
                    0 => t,
                    1 => x(t),
                    2 => y * t * t,
                    _ => 0.,
                };
                list.set(u32::from(i), value);
            }
        }
    };
    fill(model.reborrow().init_position(), &|t| 0.4 * t * t, 0.01);
    fill(model.reborrow().init_velocity(), &|t| 0.8 * t, 0.);
    fill(model.reborrow().init_acceleration(), &|_| 0.8, 0.);
    fill(model.reborrow().init_orientation(), &|_| 0., 0.);
    fill(model.reborrow().init_orientation_rate(), &|_| 0., 0.);
    let mut lanes = model.reborrow().init_lane_lines(4);
    for i in 0..4 {
        fill(lanes.reborrow().get(i), &|t| 0.4 * t * t, 0.01);
    }
    let mut edges = model.reborrow().init_road_edges(2);
    for i in 0..2 {
        fill(edges.reborrow().get(i), &|t| 0.4 * t * t, 0.01);
    }
    model.reborrow().init_lane_line_probs(4);
    model.reborrow().init_lane_line_stds(4);
    model.reborrow().init_road_edge_stds(2);
    let mut leads = model.reborrow().init_leads_v3(3);
    for i in 0..3 {
        let mut lead = leads.reborrow().get(i);
        lead.reborrow().init_x(6);
        lead.reborrow().init_v(6);
        lead.reborrow().init_x_std(6);
        lead.reborrow().init_y_std(6);
        lead.reborrow().init_v_std(6);
    }
    let mut meta = model.init_meta();
    meta.reborrow().init_desire_state(8);
    meta.reborrow().init_desire_prediction(32);
    meta.init_disengage_predictions().init_gas_press_probs(6);
}

fn fake() -> Rig {
    Rig::new(Path::new(crate::solver::fake::DIRECTORY))
}

#[test]
fn park_skips_both_solves_and_keeps_every_message() {
    let mut rig = fake();
    let driving = rig.cycle(Some(DRIVE));
    assert!(driving.contains(&"longitudinalPlan") && driving.contains(&"lateralPlan"));
    assert!(!rig.stands());
    let before = rig.solves();
    assert!(before.iter().all(|count| *count >= 1.));
    for _ in 0..40 {
        assert_eq!(
            rig.cycle(Some(PARK)),
            driving,
            "same messages at the same rate"
        );
        assert!(rig.stands());
    }
    rig.cycle(Some(DRIVE));
    // One solve each in the first cycle out of Park, and none before it.
    assert_eq!(rig.solves(), before.map(|count| count + 1.));
    assert!(!rig.stands());
}

#[test]
fn the_cycle_that_sees_the_change_solves() {
    // Loading solves as well, so count from a planner that never rested.
    let mut awake = fake();
    awake.cycle(Some(DRIVE));
    for (i, car) in [
        DRIVE,
        (GearShifter::Reverse, true, false),
        (GearShifter::Neutral, true, false),
        (GearShifter::Unknown, true, false),
        (GearShifter::Park, false, false),
        (GearShifter::Park, true, true),
    ]
    .into_iter()
    .enumerate()
    {
        let mut rig = fake();
        for _ in 0..5 {
            rig.cycle(Some(PARK));
            assert!(rig.stands(), "{i}");
        }
        rig.cycle(Some(car));
        assert!(!rig.stands(), "{i}");
        assert_eq!(rig.solves(), awake.solves(), "{i}");
        rig.cycle(Some(PARK));
        assert!(rig.stands(), "{i}");
    }
}

#[test]
fn a_silent_car_is_not_parked() {
    let mut rig = fake();
    rig.cycle(Some(PARK));
    assert!(rig.stands());
    rig.clock.0.set(120.);
    rig.cycle(None);
    assert!(!rig.stands());
}

/// The first plan after Park against a planner that never rested, with the real solvers:
/// PLANNERD_ACADOS=rust/bin/plannerd-acados cargo test -p openpilot-plannerd -- --ignored
#[test]
#[ignore = "needs the acados libraries of the device bundle"]
fn the_first_plan_after_park_equals_one_without_rest() {
    let directory = std::env::var_os("PLANNERD_ACADOS").expect("PLANNERD_ACADOS");
    let directory = Path::new(&directory);
    let (mut rested, mut awake) = (Rig::new(directory), Rig::new(directory));
    for _ in 0..20 {
        rested.cycle(Some(DRIVE));
        awake.cycle(Some(DRIVE));
    }
    for _ in 0..100 {
        rested.cycle(Some(PARK));
        assert!(rested.stands());
        // Neutral stands as Park does, and is solved.
        awake.cycle(Some((GearShifter::Neutral, true, false)));
        assert!(!awake.stands());
    }
    for cycle in 0..20 {
        rested.cycle(Some(DRIVE));
        awake.cycle(Some(DRIVE));
        assert!(!rested.stands());
        let (a, b) = (&rested.planner, &awake.planner);
        assert_eq!(a.longitudinal.mpc.solution_status, 0);
        assert_eq!(a.lateral.mpc.status, 0);
        let worst = |a: &[f64], b: &[f64]| {
            a.iter()
                .zip(b)
                .map(|(a, b)| (a - b).abs())
                .fold(0., f64::max)
        };
        let speed = worst(&a.longitudinal.mpc.speed, &b.longitudinal.mpc.speed);
        let lateral = worst(
            a.lateral.mpc.x.as_flattened(),
            b.lateral.mpc.x.as_flattened(),
        );
        println!("cycle {cycle}: speed {speed:.6} m/s, lateral {lateral:.6}");
        assert!(speed < 0.01 && lateral < 0.01, "cycle {cycle}");
    }
}
