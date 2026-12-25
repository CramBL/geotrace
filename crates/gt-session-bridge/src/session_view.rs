use gt_filter::TimeWindow;
use gt_ui_types::DisplayCategory;
use jiff::Timestamp;
use serde::de::Error as _;
use serde::{Deserialize, Deserializer, Serialize};
#[cfg(feature = "schema")]
use strum::EnumCount as _;

use crate::protocol::ErrorCode;
use crate::rfc3339;
use crate::session_state::SessionMapLayer;

#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct SetSessionView {
    pub base_layer: Option<SessionMapLayer>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    #[cfg_attr(feature = "schema", schemars(length(max = "DisplayCategory::COUNT")))]
    pub display_categories: Vec<DisplayCategoryChange>,
    pub time_filter: Option<TimeFilterChange>,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct DisplayCategoryChange {
    pub category: DisplayCategory,
    pub visible: bool,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum TimeFilterChange {
    Clear {},
    Set {
        #[serde(
            default,
            serialize_with = "rfc3339::serialize_option",
            deserialize_with = "self::deserialize_utc_bound"
        )]
        #[cfg_attr(
            feature = "schema",
            schemars(with = "Option<rfc3339::TimestampSchema>")
        )]
        start: Option<Timestamp>,
        #[serde(
            default,
            serialize_with = "rfc3339::serialize_option",
            deserialize_with = "self::deserialize_utc_bound"
        )]
        #[cfg_attr(
            feature = "schema",
            schemars(with = "Option<rfc3339::TimestampSchema>")
        )]
        end: Option<Timestamp>,
    },
}

impl TimeFilterChange {
    pub fn window(self) -> Result<TimeWindow, ErrorCode> {
        match self {
            Self::Clear {} => Ok(TimeWindow::All),
            Self::Set { start, end } => {
                if [start, end]
                    .into_iter()
                    .flatten()
                    .any(|bound| rfc3339::rfc3339_bound(bound).is_none())
                {
                    return Err(ErrorCode::InvalidTimeFilter);
                }
                match TimeWindow::from_bounds(
                    start.map(gt_types::chrono_timestamp),
                    end.map(gt_types::chrono_timestamp),
                ) {
                    TimeWindow::All | TimeWindow::Empty => Err(ErrorCode::InvalidTimeFilter),
                    window => Ok(window),
                }
            }
        }
    }
}

fn deserialize_utc_bound<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<Timestamp>, D::Error> {
    let value = Option::<String>::deserialize(deserializer)?;
    value
        .map(|time| {
            let utc = time.strip_suffix('Z').ok_or_else(|| {
                D::Error::custom("Specify time bounds as RFC 3339 UTC timestamps ending in Z")
            })?;
            if utc
                .split_once('.')
                .is_some_and(|(_, fraction)| fraction.len() > rfc3339::MAX_FRACTIONAL_DIGITS)
            {
                return Err(D::Error::custom("Time bounds support nanosecond precision"));
            }
            rfc3339::parse_timestamp(&time).map_err(D::Error::custom)
        })
        .transpose()
}
