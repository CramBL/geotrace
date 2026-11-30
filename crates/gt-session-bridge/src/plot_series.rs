use gt_query::{ChannelSchema, QueryMetric};
use gt_types::MetricKind;

use crate::protocol::ErrorCode;

/// A plot series: a built-in metric or a channel of a loaded recording.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PlotSeries {
    /// A channel of a loaded recording.
    Channel {
        /// The channel's name.
        name: String,
        /// The label of the component the reference named, when it named one.
        component: Option<String>,
    },
    /// A built-in metric.
    Metric(MetricKind),
}

/// The name of a channel and the label of one component within it.
#[derive(Debug, Clone, Copy)]
struct ComponentReference<'a> {
    name: &'a str,
    component: &'a str,
}

impl PlotSeries {
    /// Resolve a reference against the built-in metrics and the channels of the
    /// loaded recordings.
    ///
    /// A metric identifier resolves to that metric. `@name` resolves to the
    /// channel with that identifier, and `@name.component` resolves to the
    /// channel that holds that component. A bare `name` or `name.component`
    /// resolves to the single series it identifies, and a bare identifier
    /// that identifies several is ambiguous.
    ///
    /// A metric identifier wins over a channel of the same name: `@accel`
    /// reaches the channel, `accel` reaches the metric.
    pub fn resolve(reference: &str, schema: &ChannelSchema) -> Result<Self, ErrorCode> {
        if let Ok(metric) = reference.parse::<QueryMetric>() {
            return metric
                .metric_kind()
                .map(Self::Metric)
                .ok_or(ErrorCode::InvalidPlotMetric);
        }
        let prefixed = reference.strip_prefix('@');
        let body = prefixed.unwrap_or(reference);
        let (name, component) = match body.split_once('.') {
            Some((name, component)) => (name, Some(component)),
            None => (body, None),
        };
        // The query language owns the reference syntax.
        gt_query::channel_reference(name, component).ok_or(ErrorCode::UnknownPlotSeries)?;
        match component {
            Some(component) => {
                Self::component_of_channel(ComponentReference { name, component }, schema)
            }
            None if prefixed.is_some() => Self::channel_named(name, schema),
            None => Self::only_series_named(name, schema),
        }
    }

    fn channel_named(name: &str, schema: &ChannelSchema) -> Result<Self, ErrorCode> {
        if schema.get(name).is_none() {
            return Err(ErrorCode::UnknownPlotSeries);
        }
        Ok(Self::Channel {
            name: name.to_owned(),
            component: None,
        })
    }

    fn component_of_channel(
        ComponentReference { name, component }: ComponentReference<'_>,
        schema: &ChannelSchema,
    ) -> Result<Self, ErrorCode> {
        let Some(info) = schema.get(name) else {
            return Err(ErrorCode::UnknownPlotSeries);
        };
        if info.component_index(component).is_none() {
            return Err(ErrorCode::UnknownPlotComponent);
        }
        Ok(Self::Channel {
            name: name.to_owned(),
            component: Some(component.to_owned()),
        })
    }

    /// The channel a bare identifier identifies: the one whose name matches it,
    /// or the one holding a component with that label.
    fn only_series_named(name: &str, schema: &ChannelSchema) -> Result<Self, ErrorCode> {
        let mut named: Vec<(&str, Option<&str>)> = Vec::new();
        for (channel_name, info) in schema.iter_unsorted() {
            if channel_name == name {
                named.push((channel_name, None));
            } else if info.component_index(name).is_some() {
                named.push((channel_name, Some(name)));
            }
        }
        match named.as_slice() {
            [] => Err(ErrorCode::UnknownPlotSeries),
            [(only, component)] => Ok(Self::Channel {
                name: (*only).to_owned(),
                component: component.map(|component| (*component).to_owned()),
            }),
            _ => Err(ErrorCode::AmbiguousPlotSeries),
        }
    }
}

#[cfg(test)]
mod tests {
    use gt_query::{ChannelInfo, ChannelSchema};
    use proptest::prelude::*;
    use rstest::rstest;

    use super::*;

    /// The channels of the loaded recordings: two vector channels sharing a
    /// component label, and a third with a label of its own.
    fn schema() -> ChannelSchema {
        let mut schema = ChannelSchema::new();
        schema.insert(
            "accel",
            ChannelInfo {
                components: vec!["x".to_owned(), "y".to_owned()],
                ..ChannelInfo::default()
            },
        );
        schema.insert(
            "gyro",
            ChannelInfo {
                components: vec!["x".to_owned(), "y".to_owned()],
                ..ChannelInfo::default()
            },
        );
        schema.insert(
            "baro",
            ChannelInfo {
                components: vec!["pressure".to_owned()],
                ..ChannelInfo::default()
            },
        );
        schema
    }

    #[rstest]
    #[case::a_metric("velocity", PlotSeries::Metric(MetricKind::Velocity))]
    #[case::the_accel_metric_shadows_the_channel_of_the_same_name(
        "accel",
        PlotSeries::Metric(MetricKind::Accel)
    )]
    #[case::a_channel(
        "@baro",
        PlotSeries::Channel {
            name: "baro".to_owned(),
            component: None,
        }
    )]
    #[case::a_component(
        "@accel.x",
        PlotSeries::Channel {
            name: "accel".to_owned(),
            component: Some("x".to_owned()),
        }
    )]
    #[case::a_bare_channel_name(
        "baro",
        PlotSeries::Channel {
            name: "baro".to_owned(),
            component: None,
        }
    )]
    #[case::a_bare_component_label(
        "pressure",
        PlotSeries::Channel {
            name: "baro".to_owned(),
            component: Some("pressure".to_owned()),
        }
    )]
    #[case::a_bare_channel_and_component(
        "baro.pressure",
        PlotSeries::Channel {
            name: "baro".to_owned(),
            component: Some("pressure".to_owned()),
        }
    )]
    fn a_reference_resolves_to_the_series_it_identifies(
        #[case] reference: &str,
        #[case] expected: PlotSeries,
    ) {
        assert_eq!(PlotSeries::resolve(reference, &schema()), Ok(expected));
    }

    #[rstest]
    #[case::a_metric_without_a_plot_series("time", ErrorCode::InvalidPlotMetric)]
    #[case::an_unknown_channel("@motor", ErrorCode::UnknownPlotSeries)]
    #[case::an_unknown_bare_name("motor", ErrorCode::UnknownPlotSeries)]
    #[case::an_unknown_component("@accel.z", ErrorCode::UnknownPlotComponent)]
    #[case::a_component_of_an_unknown_channel("@motor.z", ErrorCode::UnknownPlotSeries)]
    #[case::a_component_label_in_two_channels("x", ErrorCode::AmbiguousPlotSeries)]
    #[case::a_component_the_query_language_refuses("@accel.X", ErrorCode::UnknownPlotSeries)]
    #[case::a_bare_component_the_query_language_refuses("accel.X", ErrorCode::UnknownPlotSeries)]
    fn an_unknown_or_ambiguous_reference_is_rejected(
        #[case] reference: &str,
        #[case] expected: ErrorCode,
    ) {
        assert_eq!(PlotSeries::resolve(reference, &schema()), Err(expected));
    }

    proptest! {
        #[test]
        fn a_resolved_channel_is_a_channel_of_the_loaded_recordings(reference in ".{0,64}") {
            let schema = schema();
            if let Ok(PlotSeries::Channel { name, component }) =
                PlotSeries::resolve(&reference, &schema)
            {
                let info = schema.get(&name).expect("a channel of the loaded recordings");
                if let Some(component) = component {
                    prop_assert!(info.component_index(&component).is_some());
                }
            }
        }
    }
}
