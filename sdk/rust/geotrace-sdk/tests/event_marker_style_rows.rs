#![expect(
    clippy::panic_in_result_fn,
    reason = "test functions mix ? propagation with assertions"
)]

use std::error::Error as StdError;

use geotrace_sdk::{EventMarkerIconChoice, EventMarkerStyle, MarkerIcon, NavFile};
use geotrace_sdk_test_util::{
    self as test_util, COLOR_HEX_ROW_BYTES, ICON_NAME_ROW_BYTES, VARIANT_PATH_ROW_BYTES,
};
use hdf5_pure::{AttrValue, FileBuilder};
use rstest::rstest;

struct StyleDatasetLengths {
    variant_path: usize,
    icon_name: usize,
    color_hex: usize,
}

impl StyleDatasetLengths {
    fn to_bytes(
        Self {
            variant_path,
            icon_name,
            color_hex,
        }: Self,
    ) -> Result<Vec<u8>, Box<dyn StdError>> {
        let mut file = FileBuilder::new();
        file.set_attr("geotrace_version", AttrValue::String("2".into()));
        test_util::add_nav_points_group_of_one_fix(&mut file);
        let mut styles = file.create_group("event_marker_styles");
        for (dataset, content, width, length) in [
            (
                "variant_path",
                b"power/boot".as_slice(),
                VARIANT_PATH_ROW_BYTES,
                variant_path,
            ),
            (
                "icon_name",
                b"wrench".as_slice(),
                ICON_NAME_ROW_BYTES,
                icon_name,
            ),
            (
                "color_hex",
                b"#FFAA00".as_slice(),
                COLOR_HEX_ROW_BYTES,
                color_hex,
            ),
        ] {
            let bytes: Vec<u8> = test_util::nul_padded_row(content, width)
                .into_iter()
                .cycle()
                .take(length)
                .collect();
            styles
                .create_dataset(dataset)
                .with_data::<u8>(&bytes)
                .with_shape(&[length as u64]);
        }
        file.add_group(styles.finish());
        Ok(file.finish()?)
    }
}

struct StyleLengthErrorCase {
    lengths: StyleDatasetLengths,
    dataset: &'static str,
    expected: usize,
    actual: usize,
}

#[rstest]
#[case::no_complete_row(1)]
#[case::after_complete_row(VARIANT_PATH_ROW_BYTES + 1)]
#[case::before_next_complete_row(2 * VARIANT_PATH_ROW_BYTES - 1)]
fn incomplete_style_variant_path_reports_the_byte_count(
    #[case] variant_path: usize,
) -> Result<(), Box<dyn StdError>> {
    let complete_rows = variant_path / VARIANT_PATH_ROW_BYTES;
    let bytes = StyleDatasetLengths::to_bytes(StyleDatasetLengths {
        variant_path,
        icon_name: complete_rows * ICON_NAME_ROW_BYTES,
        color_hex: complete_rows * COLOR_HEX_ROW_BYTES,
    })?;
    let error = NavFile::read(bytes.as_slice())
        .err()
        .ok_or("expected a style length error")?;
    assert_eq!(
        error.to_string(),
        format!(
            "dataset \"variant_path\" in group \"event_marker_styles\": expected {} rows but found {variant_path}",
            complete_rows * VARIANT_PATH_ROW_BYTES
        )
    );
    Ok(())
}

#[rstest]
#[case::short_icon(StyleLengthErrorCase {
    lengths: StyleDatasetLengths {
        variant_path: VARIANT_PATH_ROW_BYTES + 1,
        icon_name: ICON_NAME_ROW_BYTES - 1,
        color_hex: COLOR_HEX_ROW_BYTES,
    },
    dataset: "icon_name",
    expected: ICON_NAME_ROW_BYTES,
    actual: ICON_NAME_ROW_BYTES - 1,
})]
#[case::long_icon(StyleLengthErrorCase {
    lengths: StyleDatasetLengths {
        variant_path: VARIANT_PATH_ROW_BYTES + 1,
        icon_name: ICON_NAME_ROW_BYTES + 1,
        color_hex: COLOR_HEX_ROW_BYTES,
    },
    dataset: "icon_name",
    expected: ICON_NAME_ROW_BYTES,
    actual: ICON_NAME_ROW_BYTES + 1,
})]
#[case::short_color(StyleLengthErrorCase {
    lengths: StyleDatasetLengths {
        variant_path: VARIANT_PATH_ROW_BYTES + 1,
        icon_name: ICON_NAME_ROW_BYTES,
        color_hex: COLOR_HEX_ROW_BYTES - 1,
    },
    dataset: "color_hex",
    expected: COLOR_HEX_ROW_BYTES,
    actual: COLOR_HEX_ROW_BYTES - 1,
})]
#[case::long_color(StyleLengthErrorCase {
    lengths: StyleDatasetLengths {
        variant_path: VARIANT_PATH_ROW_BYTES + 1,
        icon_name: ICON_NAME_ROW_BYTES,
        color_hex: COLOR_HEX_ROW_BYTES + 1,
    },
    dataset: "color_hex",
    expected: COLOR_HEX_ROW_BYTES,
    actual: COLOR_HEX_ROW_BYTES + 1,
})]
#[case::both_short(StyleLengthErrorCase {
    lengths: StyleDatasetLengths {
        variant_path: VARIANT_PATH_ROW_BYTES + 1,
        icon_name: ICON_NAME_ROW_BYTES - 1,
        color_hex: COLOR_HEX_ROW_BYTES - 1,
    },
    dataset: "icon_name",
    expected: ICON_NAME_ROW_BYTES,
    actual: ICON_NAME_ROW_BYTES - 1,
})]
fn style_companion_length_errors_precede_the_partial_variant_path(
    #[case] StyleLengthErrorCase {
        lengths,
        dataset,
        expected,
        actual,
    }: StyleLengthErrorCase,
) -> Result<(), Box<dyn StdError>> {
    let bytes = StyleDatasetLengths::to_bytes(lengths)?;
    let error = NavFile::read(bytes.as_slice())
        .err()
        .ok_or("expected a style length error")?;
    assert_eq!(
        error.to_string(),
        format!(
            "dataset {dataset:?} in group \"event_marker_styles\": expected {expected} rows but found {actual}"
        )
    );
    Ok(())
}

#[rstest]
#[case::empty(0)]
#[case::multiple_rows(2)]
fn complete_style_tables_preserve_every_row(#[case] rows: usize) -> Result<(), Box<dyn StdError>> {
    let bytes = StyleDatasetLengths::to_bytes(StyleDatasetLengths {
        variant_path: rows * VARIANT_PATH_ROW_BYTES,
        icon_name: rows * ICON_NAME_ROW_BYTES,
        color_hex: rows * COLOR_HEX_ROW_BYTES,
    })?;
    let file = NavFile::read(bytes.as_slice())?;
    let style = EventMarkerStyle::builder()
        .variant_path("power/boot")
        .icon(EventMarkerIconChoice::Icon(MarkerIcon::Wrench))
        .color("#FFAA00")
        .build()?;
    assert_eq!(file.event_marker_styles(), vec![style; rows]);
    Ok(())
}
