use jiff::Timestamp;

/// A series' value at a moment.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SeriesValue {
    /// The moment the value was read at: the queried moment for an
    /// interpolated value, the sample's own moment for a sampled one, the
    /// first component's moment for a whole vector channel.
    pub time: Timestamp,
    /// The value in the series' own unit.
    pub value: f64,
}
