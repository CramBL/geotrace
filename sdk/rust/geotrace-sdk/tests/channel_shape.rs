#![expect(
    clippy::panic_in_result_fn,
    reason = "test functions mix ? propagation with assertions"
)]

use std::error::Error as StdError;

use geotrace_sdk::{Error, NavFile};
use geotrace_sdk_test_util as test_util;
use hdf5_pure::{AttrValue, FileBuilder, GroupBuilder};
use jiff::SignedDuration;
use rstest::rstest;

struct ChannelDatasetFixture {
    components: Vec<String>,
    time_shape: Vec<u64>,
    shape: Vec<u64>,
}

impl ChannelDatasetFixture {
    fn to_bytes(&self) -> Result<Vec<u8>, Box<dyn StdError>> {
        let mut file = FileBuilder::new();
        file.set_attr("geotrace_version", AttrValue::String("2".into()));
        test_util::add_nav_points_group_of_one_fix(&mut file);

        let mut channels = file.create_group("channels");
        let mut channel = channels.create_group("accel");
        if !self.components.is_empty() {
            channel.set_attr(
                "components",
                AttrValue::StringArray(self.components.clone()),
            );
        }
        self.write_times(&mut channel);
        self.write_values(&mut channel);
        channels.add_group(channel.finish());
        file.add_group(channels.finish());
        Ok(file.finish()?)
    }

    fn write_times(&self, channel: &mut GroupBuilder) {
        channel
            .create_dataset("time")
            .with_data::<i64>(
                &(0..self.time_shape.iter().product::<u64>())
                    .map(|index| test_util::base().as_microsecond() + index as i64)
                    .collect::<Vec<_>>(),
            )
            .with_shape(&self.time_shape);
    }

    fn write_values(&self, channel: &mut GroupBuilder) {
        channel
            .create_dataset("value")
            .with_data::<f64>(
                &(0..self.shape.iter().product::<u64>())
                    .map(|index| index as f64)
                    .collect::<Vec<_>>(),
            )
            .with_shape(&self.shape);
    }
}

#[rstest]
#[case::rank_one(vec![6])]
#[case::rank_three(vec![2, 3, 1])]
#[case::transposed(vec![3, 2])]
#[case::wrong_rows(vec![1, 6])]
#[case::wrong_components(vec![6, 1])]
fn vector_channel_values_require_sample_and_component_dimensions(
    #[case] shape: Vec<u64>,
) -> Result<(), Box<dyn StdError>> {
    let fixture = ChannelDatasetFixture {
        components: vec!["x".into(), "y".into(), "z".into()],
        time_shape: vec![2],
        shape: shape.clone(),
    };
    let bytes = fixture.to_bytes()?;
    let error = NavFile::read(bytes.as_slice())
        .err()
        .ok_or("expected a channel shape error")?;
    assert!(
        matches!(error, Error::InvalidDatasetShape { group, dataset: "value", expected, actual }
            if group == "channels/accel" && expected == vec![2, 3] && actual == shape)
    );
    Ok(())
}

#[rstest]
#[case::scalar_matrix(Vec::new(), 2, vec![2, 1], vec![2])]
#[case::scalar_rank_zero(Vec::new(), 1, vec![], vec![1])]
#[case::vector_rank_zero(vec!["x".into()], 1, vec![], vec![1, 1])]
fn channel_value_rank_mismatch_reports_the_dimensions(
    #[case] components: Vec<String>,
    #[case] samples: usize,
    #[case] shape: Vec<u64>,
    #[case] expected: Vec<u64>,
) -> Result<(), Box<dyn StdError>> {
    let bytes = ChannelDatasetFixture {
        components,
        time_shape: vec![1, samples as u64],
        shape: shape.clone(),
    }
    .to_bytes()?;
    let error = NavFile::read(bytes.as_slice())
        .err()
        .ok_or("expected a channel shape error")?;
    assert_eq!(
        error.to_string(),
        format!("channels/accel/value: expected shape {expected:?}, found {shape:?}")
    );
    Ok(())
}

#[rstest]
#[case::scalar_row(Vec::new(), vec![1, 2])]
#[case::scalar_column(Vec::new(), vec![2, 1])]
#[case::scalar_rank_zero(Vec::new(), vec![])]
#[case::scalar_rank_three(Vec::new(), vec![1, 2, 1])]
#[case::vector_row(vec!["x".into(), "y".into()], vec![1, 2])]
#[case::vector_column(vec!["x".into(), "y".into()], vec![2, 1])]
#[case::vector_rank_zero(vec!["x".into(), "y".into()], vec![])]
#[case::empty_scalar(Vec::new(), vec![0, 1])]
#[case::empty_vector(vec!["x".into(), "y".into()], vec![1, 0])]
fn channel_timestamps_require_one_sample_dimension(
    #[case] components: Vec<String>,
    #[case] time_shape: Vec<u64>,
) -> Result<(), Box<dyn StdError>> {
    let samples = time_shape.iter().product::<u64>();
    let shape = if components.is_empty() {
        vec![samples]
    } else {
        vec![samples, components.len() as u64]
    };
    let bytes = ChannelDatasetFixture {
        components,
        time_shape: time_shape.clone(),
        shape,
    }
    .to_bytes()?;
    let error = NavFile::read(bytes.as_slice())
        .err()
        .ok_or("expected a channel timestamp shape error")?;
    match error {
        Error::InvalidDatasetShape {
            group,
            dataset,
            expected,
            actual,
        } => assert_eq!(
            (group.as_str(), dataset, expected, actual),
            ("channels/accel", "time", vec![samples], time_shape),
        ),
        error => return Err(error.into()),
    }
    Ok(())
}

#[rstest]
#[case::scalar(Vec::new(), vec![2])]
#[case::vector(vec!["x".into(), "y".into(), "z".into()], vec![2, 3])]
#[case::one_component(vec!["x".into()], vec![2, 1])]
#[case::empty_scalar(Vec::new(), vec![0])]
#[case::empty_vector(vec!["x".into(), "y".into()], vec![0, 2])]
fn valid_channel_value_shapes_preserve_samples(
    #[case] components: Vec<String>,
    #[case] shape: Vec<u64>,
) -> Result<(), Box<dyn StdError>> {
    let samples = shape
        .first()
        .copied()
        .ok_or("expected a sample dimension")? as usize;
    let fixture = ChannelDatasetFixture {
        components: components.clone(),
        time_shape: vec![samples as u64],
        shape,
    };
    let bytes = fixture.to_bytes()?;
    let decoded = NavFile::read(bytes.as_slice())?;
    let channel = decoded.channels().first().ok_or("expected a channel")?;
    assert_eq!(
        (channel.components(), channel.times(), channel.values()),
        (
            components.as_slice(),
            (0..samples)
                .map(|index| test_util::base() + SignedDuration::from_micros(index as i64))
                .collect::<Vec<_>>()
                .as_slice(),
            (0..samples * components.len().max(1))
                .map(|index| index as f64)
                .collect::<Vec<_>>()
                .as_slice(),
        )
    );
    Ok(())
}

#[test]
fn channel_value_count_mismatch_preserves_the_length_error() -> Result<(), Box<dyn StdError>> {
    let bytes = ChannelDatasetFixture {
        components: vec!["x".into(), "y".into(), "z".into()],
        time_shape: vec![1, 2],
        shape: vec![2, 2],
    }
    .to_bytes()?;
    let error = NavFile::read(bytes.as_slice())
        .err()
        .ok_or("expected a channel length error")?;
    assert!(matches!(
        error,
        Error::ShapeMismatch {
            group: "channels",
            dataset: "value",
            expected: 6,
            actual: 4
        }
    ));
    Ok(())
}
