use crate::Error;

pub trait Parameters {
    fn integer(&mut self, key: &'static str) -> Result<i32, Error>;
    fn float(&mut self, key: &'static str) -> Result<f64, Error>;
    /// The stored text of a key, None when it was never written. Used for the
    /// controller switch, which the daemons read strictly (`"1"` / `"2"`).
    fn text(&mut self, key: &'static str) -> Result<Option<String>, Error>;
    /// A stored on/off setting: `default` when the key was never written, off
    /// for a stored `0`, on for anything else (the 당근웹 switches are written
    /// as `1` / `0`).
    fn boolean_or(&mut self, key: &'static str, default: bool) -> Result<bool, Error>;
    fn stopping_speed(&mut self) -> Result<f64, Error> {
        let stored = self.float("VEgoStopping").unwrap_or(f64::NAN);
        Ok(openpilot_control_policy::stopping::speed(stored).meters_per_second)
    }
}
