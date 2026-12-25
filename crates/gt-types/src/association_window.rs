use jiff::SignedDuration;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use thiserror::Error;

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(default)]
pub struct AssociationConfig {
    pub log_association_window: AssociationWindow,
}

impl Default for AssociationConfig {
    fn default() -> Self {
        Self {
            log_association_window: AssociationWindow(SignedDuration::from_secs(60)),
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct AssociationWindow(SignedDuration);

impl AssociationWindow {
    pub fn try_from_seconds(seconds: u64) -> Result<Self, InvalidAssociationWindow> {
        let seconds = i64::try_from(seconds).map_err(|_error| InvalidAssociationWindow)?;
        Self::try_from(SignedDuration::from_secs(seconds))
    }

    pub const MAX: Self = Self(SignedDuration::from_hours(365 * 24));
    pub const ZERO: Self = Self(SignedDuration::ZERO);
}

impl Serialize for AssociationWindow {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let nanoseconds = i64::try_from(self.0.as_nanos())
            .map_err(|_error| serde::ser::Error::custom(InvalidAssociationWindow))?;
        serializer.serialize_i64(nanoseconds)
    }
}

impl<'de> Deserialize<'de> for AssociationWindow {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let nanoseconds = i64::deserialize(deserializer)?;
        Self::try_from(SignedDuration::from_nanos(nanoseconds)).map_err(serde::de::Error::custom)
    }
}

impl TryFrom<SignedDuration> for AssociationWindow {
    type Error = InvalidAssociationWindow;

    fn try_from(duration: SignedDuration) -> Result<Self, Self::Error> {
        if duration < Self::ZERO.0 || duration > Self::MAX.0 {
            return Err(InvalidAssociationWindow);
        }
        Ok(Self(duration))
    }
}

impl From<AssociationWindow> for SignedDuration {
    fn from(window: AssociationWindow) -> Self {
        window.0
    }
}

#[derive(Clone, Copy, Debug, Eq, Error, PartialEq)]
#[error("association window must be between zero and 365 days")]
pub struct InvalidAssociationWindow;

#[cfg(test)]
mod tests;
