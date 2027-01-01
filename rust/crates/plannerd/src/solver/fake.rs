//! A counting stand-in for the pinned acados libraries, which exist for the device only.
//! Every solve yields rows that are not zero and reports its number as cost and time.
use super::{api::Api, Kind};
use std::ffi::{c_char, c_int, c_void, CStr};

/// Given instead of an artifact directory, this loads the stand-in.
pub const DIRECTORY: &str = "fake-acados";

type Pointer = *mut c_void;

struct Fake {
    kind: Kind,
    solves: u32,
}

extern "C" fn lateral() -> Pointer {
    Box::into_raw(Box::new(Fake {
        kind: Kind::Lateral,
        solves: 0,
    }))
    .cast()
}
extern "C" fn longitudinal() -> Pointer {
    Box::into_raw(Box::new(Fake {
        kind: Kind::Longitudinal,
        solves: 0,
    }))
    .cast()
}
extern "C" fn same(capsule: Pointer) -> Pointer {
    capsule
}
extern "C" fn done(_: Pointer) -> c_int {
    0
}
extern "C" fn free_capsule(capsule: Pointer) -> c_int {
    // SAFETY: the owning guard gives back the box of its allocator above, once.
    drop(unsafe { Box::from_raw(capsule.cast::<Fake>()) });
    0
}
extern "C" fn solve(capsule: Pointer) -> c_int {
    // SAFETY: the capsule is a live Fake, borrowed by its only owner.
    unsafe { (*capsule.cast::<Fake>()).solves += 1 };
    0
}
extern "C" fn reset(_: Pointer, _: c_int) -> c_int {
    0
}
extern "C" fn update_params(_: Pointer, _: c_int, _: *mut f64, _: c_int) -> c_int {
    0
}
extern "C" fn model_set(
    _: Pointer,
    _: Pointer,
    _: Pointer,
    _: c_int,
    _: *const c_char,
    _: Pointer,
) -> c_int {
    0
}
extern "C" fn out_set(_: Pointer, _: Pointer, _: Pointer, _: c_int, _: *const c_char, _: Pointer) {}

fn size(fake: &Fake, stage: c_int, name: &CStr) -> [c_int; 2] {
    let last = stage == c_int::try_from(fake.kind.horizon()).unwrap();
    let costs = match (fake.kind, last) {
        (Kind::Lateral, false) => 5,
        (Kind::Lateral, true) => 3,
        (Kind::Longitudinal, false) => 6,
        (Kind::Longitudinal, true) => 5,
    };
    match name.to_bytes() {
        b"u" => [1, 0],
        b"yref" => [costs, 0],
        b"W" => [costs, costs],
        b"Zl" => [4, 0],
        _ => [c_int::try_from(fake.kind.states()).unwrap(), 0],
    }
}
extern "C" fn dimensions(
    fake: Pointer,
    _: Pointer,
    _: Pointer,
    stage: c_int,
    name: *const c_char,
) -> c_int {
    // SAFETY: every getter returned the live Fake, and callers pass C string literals.
    unsafe { size(&*fake.cast::<Fake>(), stage, CStr::from_ptr(name))[0] }
}
extern "C" fn matrix(
    fake: Pointer,
    _: Pointer,
    _: Pointer,
    stage: c_int,
    name: *const c_char,
    output: *mut c_int,
) {
    // SAFETY: as in dimensions, and the output has room for two ints.
    unsafe {
        *output.cast::<[c_int; 2]>() = size(&*fake.cast::<Fake>(), stage, CStr::from_ptr(name));
    }
}
extern "C" fn out_get(
    fake: Pointer,
    _: Pointer,
    _: Pointer,
    stage: c_int,
    name: *const c_char,
    output: Pointer,
) {
    // SAFETY: as in dimensions, and the output has as many f64 as they say.
    unsafe {
        let count = size(&*fake.cast::<Fake>(), stage, CStr::from_ptr(name))[0];
        for index in 0..usize::try_from(count).unwrap() {
            *output.cast::<f64>().add(index) = 0.01;
        }
    }
}
extern "C" fn evaluate_cost(_: Pointer, _: Pointer, _: Pointer) {}
extern "C" fn get(_: Pointer, solver: Pointer, _: *const c_char, output: Pointer) {
    // SAFETY: the solver is the live Fake; callers read one f64.
    unsafe { *output.cast::<f64>() = f64::from((*solver.cast::<Fake>()).solves) };
}

pub(super) fn api(kind: Kind) -> Api {
    Api {
        _library: libloading::os::unix::Library::this().into(),
        create_capsule: match kind {
            Kind::Lateral => lateral,
            Kind::Longitudinal => longitudinal,
        },
        create: done,
        free: done,
        free_capsule,
        solve,
        reset,
        update_params,
        get_config: same,
        get_dims: same,
        get_input: same,
        get_output: same,
        get_solver: same,
        cost_set: model_set,
        constraints_set: model_set,
        out_set,
        out_get,
        dimensions,
        cost_dimensions: matrix,
        constraint_dimensions: matrix,
        evaluate_cost,
        get,
    }
}
