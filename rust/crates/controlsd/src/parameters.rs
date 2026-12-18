use crate::Error;
use openpilot_params::Params;

pub trait Parameters {
    fn integer(&mut self, key: &'static str) -> Result<i32, Error>;
    /// A stored value, or `default` when the key has never been written. A key
    /// that exists but is not a number also reads as `default`, like `integer`
    /// reads it as 0: one corrupt setting must not fail a control frame.
    fn integer_or(&mut self, key: &'static str, default: i32) -> Result<i32, Error>;
    fn float(&mut self, key: &'static str) -> Result<f64, Error>;
    fn boolean(&mut self, key: &'static str) -> Result<bool, Error>;
    fn string(&mut self, key: &'static str) -> Result<Option<String>, Error>;
    fn put_integer(&mut self, key: &'static str, value: i32) -> Result<(), Error>;
    fn put_boolean(&mut self, key: &'static str, value: bool) -> Result<(), Error>;
    /// Stores a JSON/string value (Kova's learned lane centring). Test doubles
    /// that do not need it keep the no-op default.
    fn put_string(&mut self, _key: &'static str, _value: &str) -> Result<(), Error> {
        Ok(())
    }
    /// A stored on/off setting: `default` when the key was never written, off
    /// for a stored `0`, on for anything else (the 당근웹 switches are written
    /// as `1` / `0`).
    fn boolean_or(&mut self, key: &'static str, default: bool) -> Result<bool, Error> {
        Ok(match self.string(key)? {
            None => default,
            Some(value) => value.trim() != "0",
        })
    }
    /// The off-loop writer for the learned lane centring, when this is a real
    /// Params handle: a put fsyncs and must not run inside a control frame.
    /// Test doubles keep None and store through `put_string`.
    fn learned_writer(&mut self) -> Option<crate::kova::LearnedWriter> {
        None
    }
}
pub fn raw(params: &Params, key: &str) -> Result<Vec<u8>, Error> {
    match params.get(key) {
        Ok(value) => Ok(value.unwrap_or_default()),
        Err(openpilot_params::Error::Io(_)) => Ok(Vec::new()),
        Err(error) => Err(error.into()),
    }
}
#[cfg(feature = "native")]
impl Parameters for Params {
    // A stored value that is not a number reads as 0, like a missing one:
    // a single corrupt setting must not fail every control frame.
    fn integer(&mut self, key: &'static str) -> Result<i32, Error> {
        Ok(openpilot_beepd::integer(&raw(self, key)?).unwrap_or(0))
    }
    fn integer_or(&mut self, key: &'static str, default: i32) -> Result<i32, Error> {
        let bytes = raw(self, key)?;
        if bytes.is_empty() {
            return Ok(default);
        }
        Ok(openpilot_beepd::integer(&bytes).unwrap_or(default))
    }
    fn float(&mut self, key: &'static str) -> Result<f64, Error> {
        Ok(openpilot_calibrationd::parameters::parse_float(&raw(self, key)?).unwrap_or(0.))
    }
    fn boolean(&mut self, key: &'static str) -> Result<bool, Error> {
        Ok(raw(self, key)? == b"1")
    }
    fn string(&mut self, key: &'static str) -> Result<Option<String>, Error> {
        let bytes = raw(self, key)?;
        if bytes.is_empty() {
            return Ok(None);
        }
        Ok(Some(
            String::from_utf8(bytes).map_err(|_| Error::Contract("non-UTF8 Params string"))?,
        ))
    }
    fn put_integer(&mut self, key: &'static str, value: i32) -> Result<(), Error> {
        match self.put(key, value.to_string().as_bytes()) {
            Ok(()) | Err(openpilot_params::Error::Io(_)) => Ok(()),
            Err(error) => Err(error.into()),
        }
    }
    fn put_boolean(&mut self, key: &'static str, value: bool) -> Result<(), Error> {
        match self.put_bool(key, value) {
            Ok(()) | Err(openpilot_params::Error::Io(_)) => Ok(()),
            Err(error) => Err(error.into()),
        }
    }
    fn put_string(&mut self, key: &'static str, value: &str) -> Result<(), Error> {
        match self.put(key, value.as_bytes()) {
            Ok(()) | Err(openpilot_params::Error::Io(_)) => Ok(()),
            Err(error) => Err(error.into()),
        }
    }
    fn learned_writer(&mut self) -> Option<crate::kova::LearnedWriter> {
        crate::kova::LearnedWriter::spawn(self.clone()).ok()
    }
}
