use hdf5_pure::{AttrValue, DatasetCreateProperties, DeflateLevel, FileBuilder, GroupBuilder};

use crate::BootTime;
use crate::builder;
use crate::error::{Error, FieldLocation, MARKER_LABEL_LOCATION};
use crate::fixed_width_string::{
    AnnotationField, ColorHexField, FixedWidthString, FixedWidthStringError, IconNameField,
    MarkerLabelField, VariantPathField,
};
use crate::format_version::WRITTEN_FORMAT_VERSION;
use crate::provenance::{SDK_COMMIT_TIME_ATTR, SDK_GIT_COMMIT_ATTR, SDK_VERSION_ATTR};
use crate::satellite_codec;
use crate::types::{
    Constellation, DebugTimeRepairTag, EventMarkerColor, MarkerIcon, Meta, NavFile,
};

pub(crate) struct DatasetProperties {
    shuffled_1d: DatasetCreateProperties,
    unshuffled_1d: DatasetCreateProperties,
    rows_256: DatasetCreateProperties,
}

impl DatasetProperties {
    fn fixed_width_rows(row_bytes: u64) -> DatasetCreateProperties {
        let rows_per_chunk = (CHUNK_SIZE / row_bytes).max(1);
        DatasetCreateProperties::new()
            .with_chunks(&[rows_per_chunk, row_bytes])
            .with_deflate(DEFLATE_LEVEL)
    }

    fn new() -> Self {
        Self {
            shuffled_1d: DatasetCreateProperties::new()
                .with_chunks(&[CHUNK_SIZE])
                .with_shuffle()
                .with_deflate(DEFLATE_LEVEL),
            unshuffled_1d: DatasetCreateProperties::new()
                .with_chunks(&[CHUNK_SIZE])
                .with_deflate(DEFLATE_LEVEL),
            rows_256: Self::fixed_width_rows(256),
        }
    }

    pub(crate) fn shuffled_1d(&self) -> DatasetCreateProperties {
        self.shuffled_1d.clone()
    }

    pub(crate) fn unshuffled_1d(&self) -> DatasetCreateProperties {
        self.unshuffled_1d.clone()
    }

    fn rows_256(&self) -> DatasetCreateProperties {
        self.rows_256.clone()
    }
}

/// Serialise `nav_file` to HDF5 bytes.
pub(crate) fn build_hdf5(nav_file: &NavFile) -> Result<Vec<u8>, Error> {
    let mut fb = FileBuilder::new();
    let properties = DatasetProperties::new();

    // Root attributes
    fb.set_attr(
        "geotrace_version",
        AttrValue::String(WRITTEN_FORMAT_VERSION.to_string()),
    );
    set_provenance_attrs(&mut fb, &nav_file.meta);
    if let Some(tag) = nav_file.debug_time_repair {
        let (name, repair) = match tag {
            DebugTimeRepairTag::Applied(repair) => (
                APPLIED_DEBUG_TIME_REPAIR_BACKWARD_JUMP_THRESHOLD_US_ATTR,
                repair,
            ),
            DebugTimeRepairTag::Pending(repair) => {
                (DEBUG_TIME_REPAIR_BACKWARD_JUMP_THRESHOLD_US_ATTR, repair)
            }
        };
        fb.set_attr(
            name,
            AttrValue::I64(repair.backward_jump_threshold_micros()),
        );
    }
    if let Some(title) = &nav_file.meta.title {
        fb.set_attr("meta_title", AttrValue::String(title.clone()));
    }
    if let Some(device) = &nav_file.meta.device {
        fb.set_attr("meta_device", AttrValue::String(device.clone()));
    }
    if let Some(notes) = &nav_file.meta.notes {
        fb.set_attr("meta_notes", AttrValue::String(notes.clone()));
    }
    if let Some(identity) = &nav_file.meta.identity {
        fb.set_attr("meta_identity", AttrValue::String(identity.clone()));
    }
    if let Some(travel_mode) = &nav_file.meta.travel_mode {
        fb.set_attr(
            "meta_travel_mode",
            AttrValue::String(travel_mode.name().to_owned()),
        );
    }

    write_nav_points(nav_file, &mut fb, &properties)?;
    satellite_codec::write(nav_file, &mut fb, &properties)?;
    write_markers(nav_file, &mut fb, &properties)?;
    write_event_markers(nav_file, &mut fb, &properties)?;
    write_channels(nav_file, &mut fb, &properties);
    write_bundled_logs(nav_file, &mut fb, &properties);

    Ok(fb.finish()?)
}

/// A written file holds the same build stamp as the [`NavFile`] it was written
/// from: [`NavRecorder::finish`](crate::NavRecorder::finish) stamps `meta`
/// before this runs.
fn set_provenance_attrs(fb: &mut FileBuilder, meta: &Meta) {
    if let Some(version) = &meta.sdk_version {
        fb.set_attr(SDK_VERSION_ATTR, AttrValue::String(version.clone()));
    }
    if let Some(commit) = &meta.sdk_git_commit {
        fb.set_attr(SDK_GIT_COMMIT_ATTR, AttrValue::String(commit.clone()));
    }
    if let Some(commit_time) = meta.sdk_commit_time {
        fb.set_attr(
            SDK_COMMIT_TIME_ATTR,
            AttrValue::String(commit_time.strftime("%Y-%m-%dT%H:%M:%SZ").to_string()),
        );
    }
}

/// Write ad-hoc channels as `channels/<name>/{time,value}`, with the channel's
/// unit, wrap period, description, and (for vector channels) component labels as
/// attributes on its group.
fn write_channels(nav_file: &NavFile, fb: &mut FileBuilder, properties: &DatasetProperties) {
    let channels = nav_file.channels();
    if channels.is_empty() {
        return;
    }

    let mut root = fb.create_group("channels");
    for channel in channels {
        let n = channel.times.len() as u64;
        let times: Vec<i64> = channel
            .times
            .iter()
            .copied()
            .map(builder::datetime_to_micros)
            .collect();

        let mut grp = root.create_group(&channel.name);
        if let Some(unit) = &channel.unit {
            grp.set_attr("unit", AttrValue::String(unit.to_string()));
        }
        if let Some(period) = channel.period {
            grp.set_attr("period_deg", AttrValue::F64(period.as_degrees()));
        }
        if let Some(description) = &channel.description {
            grp.set_attr("description", AttrValue::String(description.clone()));
        }
        if channel.is_vector() {
            grp.set_attr(
                "components",
                AttrValue::StringArray(channel.components.clone()),
            );
        }
        grp.create_dataset("time")
            .with_data::<i64>(&times)
            .with_shape(&[n])
            .set_attr(
                "units",
                AttrValue::String(MICROS_SINCE_EPOCH_UNITS.to_owned()),
            )
            .with_create_properties(properties.shuffled_1d());
        if channel.boot_times.iter().any(Option::is_some) {
            let boot_times: Vec<u64> = channel
                .boot_times
                .iter()
                .map(|reading| reading.map_or(BootTime::ABSENT_MICROS, BootTime::as_micros))
                .collect();
            write_boot_times(&mut grp, &boot_times, properties);
        }
        // A scalar channel is a 1-D `[n]` dataset. A vector channel is a 2-D
        // `[n, k]` dataset, so the components stay clock-locked in one column each.
        let value = grp
            .create_dataset("value")
            .with_data::<f64>(&channel.values);
        if channel.is_vector() {
            let k = channel.component_count() as u64;
            // Keep ~CHUNK_SIZE elements per chunk by dividing the row count by
            // the column count, mirroring how the string datasets chunk by row.
            let value_properties = DatasetCreateProperties::new()
                .with_chunks(&[(CHUNK_SIZE / k).max(1), k])
                .with_shuffle()
                .with_deflate(DEFLATE_LEVEL);
            value
                .with_shape(&[n, k])
                .with_create_properties(value_properties);
        } else {
            value
                .with_shape(&[n])
                .with_create_properties(properties.shuffled_1d());
        }
        root.add_group(grp.finish());
    }
    fb.add_group(root.finish());
}

fn write_bundled_logs(nav_file: &NavFile, fb: &mut FileBuilder, properties: &DatasetProperties) {
    let bundled_logs = nav_file.bundled_logs();
    if bundled_logs.is_empty() {
        return;
    }

    let mut root = fb.create_group("logs");
    for log in bundled_logs {
        let bytes = log.text().as_bytes();
        let mut grp = root.create_group(log.name());
        grp.create_dataset("text")
            .with_data::<u8>(bytes)
            .with_shape(&[bytes.len() as u64])
            .set_attr("encoding", AttrValue::String("utf-8".to_owned()))
            .with_create_properties(properties.unshuffled_1d());
        root.add_group(grp.finish());
    }
    fb.add_group(root.finish());
}

/// Write the boot-clock readings of a group that stores one reading per row.
pub(crate) fn write_boot_times(
    group: &mut GroupBuilder,
    values: &[u64],
    properties: &DatasetProperties,
) {
    group
        .create_dataset("boot_time_us")
        .with_data::<u64>(values)
        .with_shape(&[values.len() as u64])
        .set_attr("units", AttrValue::String(BOOT_TIME_UNITS.to_owned()))
        .set_attr(
            "absent_sentinel",
            AttrValue::String(ABSENT_SENTINEL_LABEL.to_owned()),
        )
        .with_create_properties(properties.shuffled_1d());
}

fn write_nav_points(
    nav_file: &NavFile,
    fb: &mut FileBuilder,
    properties: &DatasetProperties,
) -> Result<(), Error> {
    let points = nav_file.nav_points();
    let n = points.len();

    let times: Vec<i64> = points
        .iter()
        .map(|p| builder::datetime_to_micros(p.fix.effective_gps_time()))
        .collect();
    let gps_times: Vec<u64> = points
        .iter()
        .enumerate()
        .map(|(record, p)| {
            builder::opt_datetime_to_u64(
                p.fix.gps_time(),
                FieldLocation {
                    group: "nav_points",
                    dataset: "gps_time_us",
                },
                record,
            )
        })
        .collect::<Result<_, Error>>()?;
    let sys_times: Vec<u64> = points
        .iter()
        .enumerate()
        .map(|(record, p)| {
            builder::opt_datetime_to_u64(
                p.fix.sys_time(),
                FieldLocation {
                    group: "nav_points",
                    dataset: "sys_time_us",
                },
                record,
            )
        })
        .collect::<Result<_, Error>>()?;
    let lats: Vec<f64> = points.iter().map(|p| p.fix.lat.as_degrees()).collect();
    let lons: Vec<f64> = points.iter().map(|p| p.fix.lon.as_degrees()).collect();
    let headings: Vec<f64> = points
        .iter()
        .map(|p| p.fix.heading.map_or(f64::NAN, |h| h.as_degrees()))
        .collect();
    let speeds: Vec<f64> = points
        .iter()
        .map(|p| p.fix.speed.map_or(f64::NAN, |v| v.as_meters_per_second()))
        .collect();
    let ephs: Vec<f64> = points
        .iter()
        .map(|p| p.fix.eph_m.unwrap_or(f64::NAN))
        .collect();

    let mut grp = fb.create_group("nav_points");

    if points.iter().any(|point| point.fix.boot_time.is_some()) {
        let boot_times: Vec<u64> = points
            .iter()
            .map(|point| {
                point
                    .fix
                    .boot_time
                    .map_or(BootTime::ABSENT_MICROS, BootTime::as_micros)
            })
            .collect();
        write_boot_times(&mut grp, &boot_times, properties);
    }

    grp.create_dataset("time")
        .with_data::<i64>(&times)
        .with_shape(&[n as u64])
        .set_attr(
            "units",
            AttrValue::String(MICROS_SINCE_EPOCH_UNITS.to_owned()),
        )
        .with_create_properties(properties.shuffled_1d());
    grp.create_dataset("gps_time_us")
        .with_data::<u64>(&gps_times)
        .with_shape(&[n as u64])
        .set_attr(
            "units",
            AttrValue::String(MICROS_SINCE_EPOCH_UNITS.to_owned()),
        )
        .set_attr(
            "absent_sentinel",
            AttrValue::String(ABSENT_SENTINEL_LABEL.to_owned()),
        )
        .with_create_properties(properties.shuffled_1d());
    grp.create_dataset("sys_time_us")
        .with_data::<u64>(&sys_times)
        .with_shape(&[n as u64])
        .set_attr(
            "units",
            AttrValue::String(MICROS_SINCE_EPOCH_UNITS.to_owned()),
        )
        .set_attr(
            "absent_sentinel",
            AttrValue::String(ABSENT_SENTINEL_LABEL.to_owned()),
        )
        .with_create_properties(properties.shuffled_1d());
    grp.create_dataset("lat")
        .with_data::<f64>(&lats)
        .with_shape(&[n as u64])
        .set_attr("units", AttrValue::String("degrees".into()))
        .with_create_properties(properties.shuffled_1d());
    grp.create_dataset("lon")
        .with_data::<f64>(&lons)
        .with_shape(&[n as u64])
        .set_attr("units", AttrValue::String("degrees".into()))
        .with_create_properties(properties.shuffled_1d());
    grp.create_dataset("heading")
        .with_data::<f64>(&headings)
        .with_shape(&[n as u64])
        .set_attr("units", AttrValue::String("degrees".into()))
        .set_attr("nan_means", AttrValue::String("absent".into()))
        .with_create_properties(properties.shuffled_1d());
    grp.create_dataset("speed_mps")
        .with_data::<f64>(&speeds)
        .with_shape(&[n as u64])
        .set_attr("units", AttrValue::String("m/s".into()))
        .set_attr("nan_means", AttrValue::String("absent".into()))
        .with_create_properties(properties.shuffled_1d());
    grp.create_dataset("eph_m")
        .with_data::<f64>(&ephs)
        .with_shape(&[n as u64])
        .set_attr("units", AttrValue::String("metres".into()))
        .set_attr("nan_means", AttrValue::String("absent".into()))
        .with_create_properties(properties.shuffled_1d());

    for (name, values, encoding) in [
        (
            "state",
            points
                .iter()
                .map(|p| p.fix.state.map_or(0, |v| v as u8))
                .collect::<Vec<_>>(),
            "0=absent,1=Fix,2=NoFix,3=EstimatedOnly,4=Unknown",
        ),
        (
            "method",
            points
                .iter()
                .map(|p| p.fix.method.map_or(0, |v| v as u8))
                .collect(),
            "0=absent,1=Autonomous,2=Differential,3=RtkFloat,4=RtkFixed,5=DeadReckoning,6=Hybrid,7=Other",
        ),
        (
            "dimension",
            points
                .iter()
                .map(|p| p.fix.dimension.map_or(0, |v| v as u8))
                .collect(),
            "0=absent,1=TwoD,2=ThreeD",
        ),
        (
            "position_provenance",
            points
                .iter()
                .map(|p| p.fix.position_provenance.map_or(0, |v| v as u8))
                .collect(),
            "0=absent,1=SourceProvided,2=SdkSynthesized",
        ),
        (
            "used_count_present",
            points
                .iter()
                .map(|p| u8::from(p.fix.used_count.is_some()))
                .collect(),
            "0=absent,1=present",
        ),
    ] {
        grp.create_dataset(name)
            .with_data::<u8>(&values)
            .with_shape(&[n as u64])
            .set_attr("encoding", AttrValue::String(encoding.into()))
            .with_create_properties(properties.shuffled_1d());
    }
    let used_counts: Vec<u32> = points
        .iter()
        .map(|p| p.fix.used_count.unwrap_or(0))
        .collect();
    grp.create_dataset("used_count")
        .with_data::<u32>(&used_counts)
        .with_shape(&[n as u64])
        .with_create_properties(properties.shuffled_1d());
    for (name, values) in [
        (
            "hdop",
            points
                .iter()
                .map(|p| p.fix.hdop.unwrap_or(f64::NAN))
                .collect::<Vec<_>>(),
        ),
        (
            "vdop",
            points
                .iter()
                .map(|p| p.fix.vdop.unwrap_or(f64::NAN))
                .collect(),
        ),
        (
            "pdop",
            points
                .iter()
                .map(|p| p.fix.pdop.unwrap_or(f64::NAN))
                .collect(),
        ),
    ] {
        grp.create_dataset(name)
            .with_data::<f64>(&values)
            .with_shape(&[n as u64])
            .set_attr("units", AttrValue::String("dimensionless".into()))
            .set_attr("nan_means", AttrValue::String("absent".into()))
            .with_create_properties(properties.shuffled_1d());
    }

    fb.add_group(grp.finish());

    Ok(())
}

fn write_markers(
    nav_file: &NavFile,
    fb: &mut FileBuilder,
    properties: &DatasetProperties,
) -> Result<(), Error> {
    let markers = nav_file.markers();
    if markers.is_empty() {
        return Ok(());
    }

    let k = markers.len();
    let mut times: Vec<i64> = Vec::with_capacity(k);
    let mut lats: Vec<f64> = Vec::with_capacity(k);
    let mut lons: Vec<f64> = Vec::with_capacity(k);
    let mut icons: Vec<u8> = Vec::with_capacity(k);
    let mut label_flat: Vec<u8> = Vec::with_capacity(k * 256);

    for marker in markers {
        times.push(builder::datetime_to_micros(marker.annotation.time));
        lats.push(marker.lat.as_degrees());
        lons.push(marker.lon.as_degrees());
        icons.push(marker.annotation.icon.wire_code());

        label_flat.extend_from_slice(&encode_field_row(
            MARKER_LABEL_LOCATION,
            MarkerLabelField::new(marker.annotation.label.as_deref().unwrap_or("")),
        )?);
    }

    let mut grp = fb.create_group("markers");
    grp.create_dataset("time")
        .with_data::<i64>(&times)
        .with_shape(&[k as u64])
        .set_attr(
            "units",
            AttrValue::String(MICROS_SINCE_EPOCH_UNITS.to_owned()),
        )
        .with_create_properties(properties.shuffled_1d());
    grp.create_dataset("lat")
        .with_data::<f64>(&lats)
        .with_shape(&[k as u64])
        .set_attr("units", AttrValue::String("degrees".into()))
        .with_create_properties(properties.shuffled_1d());
    grp.create_dataset("lon")
        .with_data::<f64>(&lons)
        .with_shape(&[k as u64])
        .set_attr("units", AttrValue::String("degrees".into()))
        .with_create_properties(properties.shuffled_1d());
    grp.create_dataset("icon")
        .with_data::<u8>(&icons)
        .with_shape(&[k as u64])
        .set_attr(
            "encoding",
            AttrValue::String(MarkerIcon::encoding_attribute()),
        )
        .with_create_properties(properties.unshuffled_1d());
    grp.create_dataset("label")
        .with_data::<u8>(&label_flat)
        .with_shape(&[k as u64, 256])
        .set_attr(
            "encoding",
            AttrValue::String("UTF-8 null-padded to 256 bytes, max 255 content bytes".into()),
        )
        .with_create_properties(properties.rows_256());
    fb.add_group(grp.finish());

    Ok(())
}

fn encode_field_row<const ROW_BYTES: usize>(
    location: FieldLocation,
    field: Result<FixedWidthString<ROW_BYTES>, FixedWidthStringError>,
) -> Result<[u8; ROW_BYTES], Error> {
    field
        .map(|field| field.encode_row())
        .map_err(|source| Error::unwritable_field(location, source))
}

fn write_event_markers(
    nav_file: &NavFile,
    fb: &mut FileBuilder,
    properties: &DatasetProperties,
) -> Result<(), Error> {
    let em = nav_file.event_markers();
    let styles = nav_file.event_marker_styles();

    if !em.is_empty() {
        let n = em.len();
        let mut sys_times: Vec<u64> = Vec::with_capacity(n);
        let mut boot_times: Vec<u64> = Vec::with_capacity(n);
        let mut lats: Vec<f64> = Vec::with_capacity(n);
        let mut lons: Vec<f64> = Vec::with_capacity(n);
        let mut vp_flat: Vec<u8> = Vec::with_capacity(n * 256);
        let mut ann_flat: Vec<u8> = Vec::with_capacity(n * 512);

        for (record, m) in em.iter().enumerate() {
            sys_times.push(builder::datetime_to_u64(
                m.time.sys_time,
                FieldLocation {
                    group: "event_markers",
                    dataset: "sys_time_us",
                },
                record,
            )?);
            boot_times.push(
                m.time
                    .boot_time
                    .map_or(BootTime::ABSENT_MICROS, BootTime::as_micros),
            );
            lats.push(m.lat.as_degrees());
            lons.push(m.lon.as_degrees());

            vp_flat.extend_from_slice(&encode_field_row(
                FieldLocation {
                    group: "event_markers",
                    dataset: "variant_path",
                },
                VariantPathField::new(&m.variant_path),
            )?);

            ann_flat.extend_from_slice(&encode_field_row(
                FieldLocation {
                    group: "event_markers",
                    dataset: "annotation",
                },
                AnnotationField::new(m.annotation.as_deref().unwrap_or("")),
            )?);
        }

        let mut grp = fb.create_group("event_markers");
        if em.iter().any(|marker| marker.time.boot_time.is_some()) {
            write_boot_times(&mut grp, &boot_times, properties);
        }
        grp.create_dataset("sys_time_us")
            .with_data::<u64>(&sys_times)
            .with_shape(&[n as u64])
            .set_attr(
                "units",
                AttrValue::String(MICROS_SINCE_EPOCH_UNITS.to_owned()),
            )
            .set_attr(
                "absent_sentinel",
                AttrValue::String(ABSENT_SENTINEL_LABEL.to_owned()),
            )
            .with_create_properties(properties.shuffled_1d());
        grp.create_dataset("lat")
            .with_data::<f64>(&lats)
            .with_shape(&[n as u64])
            .set_attr("units", AttrValue::String("degrees".into()))
            .with_create_properties(properties.shuffled_1d());
        grp.create_dataset("lon")
            .with_data::<f64>(&lons)
            .with_shape(&[n as u64])
            .set_attr("units", AttrValue::String("degrees".into()))
            .with_create_properties(properties.shuffled_1d());
        grp.create_dataset("variant_path")
            .with_data::<u8>(&vp_flat)
            .with_shape(&[n as u64, 256])
            .set_attr(
                "encoding",
                AttrValue::String("UTF-8 null-padded to 256 bytes, max 255 content bytes".into()),
            )
            .with_create_properties(properties.rows_256());
        grp.create_dataset("annotation")
            .with_data::<u8>(&ann_flat)
            .with_shape(&[n as u64, 512])
            .set_attr(
                "encoding",
                AttrValue::String("UTF-8 null-padded to 512 bytes, empty = no annotation".into()),
            )
            .with_create_properties(DatasetProperties::fixed_width_rows(512));
        fb.add_group(grp.finish());
    }

    if !styles.is_empty() {
        let m = styles.len();
        let mut vp_flat: Vec<u8> = Vec::with_capacity(m * 256);
        let mut icon_flat: Vec<u8> = Vec::with_capacity(m * 32);
        let mut color_flat: Vec<u8> = Vec::with_capacity(m * 8);

        for s in styles {
            vp_flat.extend_from_slice(&encode_field_row(
                FieldLocation {
                    group: "event_marker_styles",
                    dataset: "variant_path",
                },
                VariantPathField::new(&s.variant_path),
            )?);

            icon_flat.extend_from_slice(&encode_field_row(
                FieldLocation {
                    group: "event_marker_styles",
                    dataset: "icon_name",
                },
                IconNameField::new(s.icon.wire_name()),
            )?);

            let color_hex = match &s.color {
                EventMarkerColor::Auto => "",
                EventMarkerColor::Hex(hex) | EventMarkerColor::Unrecognized(hex) => hex.as_str(),
            };
            color_flat.extend_from_slice(&encode_field_row(
                FieldLocation {
                    group: "event_marker_styles",
                    dataset: "color_hex",
                },
                ColorHexField::new(color_hex),
            )?);
        }

        let mut grp = fb.create_group("event_marker_styles");
        grp.create_dataset("variant_path")
            .with_data::<u8>(&vp_flat)
            .with_shape(&[m as u64, 256])
            .with_create_properties(properties.rows_256());
        grp.create_dataset("icon_name")
            .with_data::<u8>(&icon_flat)
            .with_shape(&[m as u64, 32])
            .set_attr(
                "encoding",
                AttrValue::String("lowercase MarkerIcon variant name, null-padded".into()),
            )
            .with_create_properties(DatasetProperties::fixed_width_rows(32));
        grp.create_dataset("color_hex")
            .with_data::<u8>(&color_flat)
            .with_shape(&[m as u64, 8])
            .set_attr(
                "encoding",
                AttrValue::String("#RRGGBB null-padded to 8 bytes".into()),
            )
            .with_create_properties(DatasetProperties::fixed_width_rows(8));
        fb.add_group(grp.finish());
    }

    Ok(())
}

pub(crate) fn decode_tracked_constellation(code: u8) -> Result<Constellation, Error> {
    Constellation::from_wire_code(code, "tracked_sats/constellation")
}

/// Number of elements per chunk for 1-D compressed datasets.
///
/// 8 192 elements gives ≥ 8 KiB per chunk across all element sizes used here
/// (1 B for u8, 4 B for f32/u32, 8 B for f64/i64/u64), which is enough for
/// deflate to compress effectively.
const CHUNK_SIZE: u64 = 8_192;

const DEFLATE_LEVEL: DeflateLevel = DeflateLevel::Six;

/// The `units` attribute value shared by every microsecond timestamp dataset.
const MICROS_SINCE_EPOCH_UNITS: &str = "microseconds since 1970-01-01T00:00:00Z";

/// The `units` attribute value shared by every boot-clock reading dataset.
const BOOT_TIME_UNITS: &str = "microseconds since boot";

/// The `absent_sentinel` attribute value of every dataset that encodes an
/// absent reading as `u64::MAX`.
const ABSENT_SENTINEL_LABEL: &str = "u64::MAX";

pub(crate) const DEBUG_TIME_REPAIR_BACKWARD_JUMP_THRESHOLD_US_ATTR: &str =
    "debug_time_repair_backward_jump_threshold_us";
pub(crate) const APPLIED_DEBUG_TIME_REPAIR_BACKWARD_JUMP_THRESHOLD_US_ATTR: &str =
    "applied_debug_time_repair_backward_jump_threshold_us";

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::num::NonZeroU32;

    use hdf5_pure::{File, FilterParameters, Group};
    use jiff::Timestamp;

    use super::*;
    use crate::{
        Angle, Annotation, BundledLog, Channel, EventMarker, EventMarkerIconChoice,
        EventMarkerStyle, EventTime, NavFileBuilder, NavFix, NavFixTime, SatelliteCoverage,
        SatelliteIdentity, SatelliteMembership, SatelliteObservation, SatelliteObservationReport,
        SatelliteScope, SatelliteUsage, SatelliteUsageReport,
    };

    fn attrs_of_a_file_with(meta: &Meta) -> BTreeMap<String, AttrValue> {
        let mut fb = FileBuilder::new();
        set_provenance_attrs(&mut fb, meta);
        let file = File::from_bytes(fb.finish().expect("build")).expect("read");
        file.root().attrs().expect("attrs")
    }

    fn collect_dataset_settings(
        group: &Group,
        prefix: &str,
        out: &mut BTreeMap<String, (Option<Vec<u64>>, Vec<FilterParameters>)>,
    ) {
        for name in group.datasets().expect("datasets") {
            let dataset = group.dataset(&name).expect("dataset");
            let path = if prefix.is_empty() {
                name
            } else {
                format!("{prefix}/{name}")
            };
            let chunk_shape = dataset.chunk_shape().expect("chunk_shape");
            let filters = dataset
                .filter_pipeline()
                .expect("filter_pipeline")
                .into_iter()
                .map(|filter| filter.parameters())
                .collect();
            out.insert(path, (chunk_shape, filters));
        }
        for name in group.groups().expect("groups") {
            let subgroup = group.group(&name).expect("subgroup");
            let next_prefix = if prefix.is_empty() {
                name
            } else {
                format!("{prefix}/{name}")
            };
            collect_dataset_settings(&subgroup, &next_prefix, out);
        }
    }

    fn full_nav_file() -> NavFile {
        let t0 = "2026-02-01T15:00:00Z"
            .parse::<Timestamp>()
            .expect("valid timestamp");
        let boot = BootTime::from_micros(1_000_000).expect("valid boot time");

        let mut recorder = NavFileBuilder::new().open();
        recorder.add_nav_fix(
            NavFix::builder()
                .time(NavFixTime::Receiver(t0))
                .boot_time(boot)
                .lat(Angle::degrees(51.5))
                .lon(Angle::degrees(-0.1))
                .build(),
        );
        recorder.add_satellite_usage_report(SatelliteUsageReport {
            time: NavFixTime::Receiver(t0),
            boot_time: Some(boot),
            placement: None,
            scope: SatelliteScope::Global,
            coverage: SatelliteCoverage::Complete,
            reported_count: Some(1),
            satellites: vec![SatelliteUsage::new(
                SatelliteIdentity::new(Constellation::Gps, 5),
                SatelliteMembership::Used,
            )],
        });
        recorder.add_satellite_observation_report(SatelliteObservationReport {
            time: NavFixTime::Receiver(t0),
            boot_time: Some(boot),
            placement: None,
            scope: SatelliteScope::Global,
            coverage: SatelliteCoverage::Complete,
            reported_count: Some(1),
            satellites: vec![SatelliteObservation {
                identity: SatelliteIdentity::new(Constellation::Gps, 5),
                elevation: Some(45.0),
                azimuth: Some(90.0),
                snr: Some(32.5),
            }],
        });
        recorder.add_annotation(
            Annotation::builder()
                .time(t0)
                .label("mark")
                .icon(MarkerIcon::Warning)
                .build()
                .expect("valid annotation"),
        );
        recorder.add_event_marker(
            EventMarker::builder()
                .time(EventTime::builder().sys_time(t0).boot_time(boot).build())
                .variant_path("power/boot")
                .annotation("started")
                .build()
                .expect("valid event marker"),
        );
        recorder.add_event_marker_style(
            EventMarkerStyle::builder()
                .variant_path("power/boot")
                .icon(EventMarkerIconChoice::Icon(MarkerIcon::Warning))
                .color("#ff0000")
                .build()
                .expect("valid event marker style"),
        );

        let scalar = Channel::builder()
            .name("voltage")
            .times(vec![t0])
            .boot_times(vec![Some(boot)])
            .values(vec![12.3])
            .build()
            .expect("scalar channel");
        recorder.add_channel(scalar);

        let vector = Channel::builder()
            .name("accel")
            .components(["x", "y", "z"])
            .times(vec![t0])
            .values(vec![0.1, 0.2, 9.8])
            .build()
            .expect("vector channel");
        recorder.add_channel(vector);

        recorder.add_bundled_log(
            BundledLog::new("syslog", "2026-02-01T15:00:00Z boot ok\n").expect("valid log"),
        );
        recorder.finish().expect("finish")
    }

    #[test]
    fn every_written_dataset_keeps_its_chunk_shape_and_filter_pipeline() {
        let nav_file = full_nav_file();
        let file = File::from_bytes(build_hdf5(&nav_file).expect("build")).expect("read");
        let mut actual = BTreeMap::new();
        collect_dataset_settings(&file.root(), "", &mut actual);

        let shuffled_1 = vec![
            FilterParameters::Shuffle(NonZeroU32::new(1).expect("non-zero")),
            FilterParameters::Deflate(DeflateLevel::Six),
        ];
        let shuffled_4 = vec![
            FilterParameters::Shuffle(NonZeroU32::new(4).expect("non-zero")),
            FilterParameters::Deflate(DeflateLevel::Six),
        ];
        let shuffled_8 = vec![
            FilterParameters::Shuffle(NonZeroU32::new(8).expect("non-zero")),
            FilterParameters::Deflate(DeflateLevel::Six),
        ];
        let deflate_only = vec![FilterParameters::Deflate(DeflateLevel::Six)];

        let expected: BTreeMap<String, (Option<Vec<u64>>, Vec<FilterParameters>)> = [
            ("channels/accel/time", vec![8_192], shuffled_8.clone()),
            ("channels/accel/value", vec![2_730, 3], shuffled_8.clone()),
            (
                "channels/voltage/boot_time_us",
                vec![8_192],
                shuffled_8.clone(),
            ),
            ("channels/voltage/time", vec![8_192], shuffled_8.clone()),
            ("channels/voltage/value", vec![8_192], shuffled_8.clone()),
            (
                "event_marker_styles/color_hex",
                vec![1_024, 8],
                deflate_only.clone(),
            ),
            (
                "event_marker_styles/icon_name",
                vec![256, 32],
                deflate_only.clone(),
            ),
            (
                "event_marker_styles/variant_path",
                vec![32, 256],
                deflate_only.clone(),
            ),
            (
                "event_markers/annotation",
                vec![16, 512],
                deflate_only.clone(),
            ),
            (
                "event_markers/boot_time_us",
                vec![8_192],
                shuffled_8.clone(),
            ),
            ("event_markers/lat", vec![8_192], shuffled_8.clone()),
            ("event_markers/lon", vec![8_192], shuffled_8.clone()),
            ("event_markers/sys_time_us", vec![8_192], shuffled_8.clone()),
            (
                "event_markers/variant_path",
                vec![32, 256],
                deflate_only.clone(),
            ),
            ("logs/syslog/text", vec![8_192], deflate_only.clone()),
            ("markers/icon", vec![8_192], deflate_only.clone()),
            ("markers/label", vec![32, 256], deflate_only.clone()),
            ("markers/lat", vec![8_192], shuffled_8.clone()),
            ("markers/lon", vec![8_192], shuffled_8.clone()),
            ("markers/time", vec![8_192], shuffled_8.clone()),
            ("nav_points/boot_time_us", vec![8_192], shuffled_8.clone()),
            ("nav_points/dimension", vec![8_192], shuffled_1.clone()),
            ("nav_points/eph_m", vec![8_192], shuffled_8.clone()),
            ("nav_points/gps_time_us", vec![8_192], shuffled_8.clone()),
            ("nav_points/hdop", vec![8_192], shuffled_8.clone()),
            ("nav_points/heading", vec![8_192], shuffled_8.clone()),
            ("nav_points/lat", vec![8_192], shuffled_8.clone()),
            ("nav_points/lon", vec![8_192], shuffled_8.clone()),
            ("nav_points/method", vec![8_192], shuffled_1.clone()),
            ("nav_points/pdop", vec![8_192], shuffled_8.clone()),
            (
                "nav_points/position_provenance",
                vec![8_192],
                shuffled_1.clone(),
            ),
            ("nav_points/speed_mps", vec![8_192], shuffled_8.clone()),
            ("nav_points/state", vec![8_192], shuffled_1.clone()),
            ("nav_points/sys_time_us", vec![8_192], shuffled_8.clone()),
            ("nav_points/time", vec![8_192], shuffled_8.clone()),
            ("nav_points/used_count", vec![8_192], shuffled_4.clone()),
            ("nav_points/used_count_present", vec![8_192], shuffled_1),
            ("nav_points/vdop", vec![8_192], shuffled_8.clone()),
            (
                "satellite_observation_reports/boot_time_us",
                vec![8_192],
                shuffled_8.clone(),
            ),
            (
                "satellite_observation_reports/coverage",
                vec![8_192],
                deflate_only.clone(),
            ),
            (
                "satellite_observation_reports/gps_time_us",
                vec![8_192],
                shuffled_8.clone(),
            ),
            (
                "satellite_observation_reports/input_order",
                vec![8_192],
                shuffled_8.clone(),
            ),
            (
                "satellite_observation_reports/nav_point_idx",
                vec![8_192],
                shuffled_8.clone(),
            ),
            (
                "satellite_observation_reports/normalized_time_us",
                vec![8_192],
                shuffled_8.clone(),
            ),
            (
                "satellite_observation_reports/reported_count",
                vec![8_192],
                shuffled_4.clone(),
            ),
            (
                "satellite_observation_reports/reported_count_present",
                vec![8_192],
                deflate_only.clone(),
            ),
            (
                "satellite_observation_reports/scope",
                vec![8_192],
                shuffled_4.clone(),
            ),
            (
                "satellite_observation_reports/sys_time_us",
                vec![8_192],
                shuffled_8.clone(),
            ),
            (
                "satellite_observations/azimuth",
                vec![8_192],
                shuffled_4.clone(),
            ),
            (
                "satellite_observations/constellation",
                vec![8_192],
                deflate_only.clone(),
            ),
            (
                "satellite_observations/elevation",
                vec![8_192],
                shuffled_4.clone(),
            ),
            (
                "satellite_observations/prn",
                vec![8_192],
                shuffled_4.clone(),
            ),
            (
                "satellite_observations/report_idx",
                vec![8_192],
                shuffled_8.clone(),
            ),
            (
                "satellite_observations/snr",
                vec![8_192],
                shuffled_4.clone(),
            ),
            (
                "satellite_usage/constellation",
                vec![8_192],
                deflate_only.clone(),
            ),
            (
                "satellite_usage/membership",
                vec![8_192],
                deflate_only.clone(),
            ),
            ("satellite_usage/prn", vec![8_192], shuffled_4.clone()),
            (
                "satellite_usage/report_idx",
                vec![8_192],
                shuffled_8.clone(),
            ),
            (
                "satellite_usage_reports/boot_time_us",
                vec![8_192],
                shuffled_8.clone(),
            ),
            (
                "satellite_usage_reports/coverage",
                vec![8_192],
                deflate_only.clone(),
            ),
            (
                "satellite_usage_reports/gps_time_us",
                vec![8_192],
                shuffled_8.clone(),
            ),
            (
                "satellite_usage_reports/input_order",
                vec![8_192],
                shuffled_8.clone(),
            ),
            (
                "satellite_usage_reports/nav_point_idx",
                vec![8_192],
                shuffled_8.clone(),
            ),
            (
                "satellite_usage_reports/normalized_time_us",
                vec![8_192],
                shuffled_8.clone(),
            ),
            (
                "satellite_usage_reports/reported_count",
                vec![8_192],
                shuffled_4.clone(),
            ),
            (
                "satellite_usage_reports/reported_count_present",
                vec![8_192],
                deflate_only,
            ),
            ("satellite_usage_reports/scope", vec![8_192], shuffled_4),
            (
                "satellite_usage_reports/sys_time_us",
                vec![8_192],
                shuffled_8,
            ),
        ]
        .into_iter()
        .map(|(path, chunk, filters)| (path.to_owned(), (Some(chunk), filters)))
        .collect();

        assert_eq!(actual, expected);
    }

    #[test]
    fn empty_nav_file_datasets_keep_chunk_shape_and_filters() {
        let nav_file = NavFile {
            meta: Meta::default(),
            debug_time_repair: None,
            nav_points: Vec::new(),
            markers: Vec::new(),
            event_markers: Vec::new(),
            event_marker_styles: Vec::new(),
            channels: Vec::new(),
            bundled_logs: Vec::new(),
        };

        let file = File::from_bytes(build_hdf5(&nav_file).expect("build")).expect("read");
        let mut actual = BTreeMap::new();
        collect_dataset_settings(&file.root(), "", &mut actual);

        assert!(!actual.is_empty());
        for (path, (chunk_shape, filters)) in actual {
            assert_eq!(chunk_shape, Some(vec![CHUNK_SIZE]), "dataset {path}");
            assert!(
                matches!(
                    filters.as_slice(),
                    [
                        FilterParameters::Shuffle(_),
                        FilterParameters::Deflate(DeflateLevel::Six),
                    ]
                ),
                "dataset {path}: unexpected filters {filters:?}"
            );
        }
    }

    #[test]
    fn a_written_file_stamps_format_version_3() {
        let nav_file = NavFile {
            meta: Meta::default(),
            debug_time_repair: None,
            nav_points: Vec::new(),
            markers: Vec::new(),
            event_markers: Vec::new(),
            event_marker_styles: Vec::new(),
            channels: Vec::new(),
            bundled_logs: Vec::new(),
        };

        let file = File::from_bytes(build_hdf5(&nav_file).expect("build")).expect("read");
        let attrs = file.root().attrs().expect("attrs");

        assert_eq!(
            attrs.get("geotrace_version").and_then(AttrValue::as_str),
            Some("3")
        );
    }

    #[test]
    fn a_stamp_with_a_commit_writes_the_commit_and_its_time() {
        let attrs = attrs_of_a_file_with(&Meta {
            sdk_version: Some("0.4.2".to_owned()),
            sdk_git_commit: Some("0123456789abcdef0123456789abcdef01234567".to_owned()),
            sdk_commit_time: Some(
                "2026-02-01T15:00:00Z"
                    .parse::<Timestamp>()
                    .expect("a valid RFC 3339 timestamp"),
            ),
            ..Meta::default()
        });

        assert_eq!(
            attrs.get(SDK_GIT_COMMIT_ATTR).and_then(AttrValue::as_str),
            Some("0123456789abcdef0123456789abcdef01234567")
        );
        assert_eq!(
            attrs.get(SDK_COMMIT_TIME_ATTR).and_then(AttrValue::as_str),
            Some("2026-02-01T15:00:00Z")
        );
        assert_eq!(
            attrs.get(SDK_VERSION_ATTR).and_then(AttrValue::as_str),
            Some("0.4.2")
        );
    }

    #[test]
    fn a_file_with_no_stamp_writes_no_provenance_attribute() {
        let attrs = attrs_of_a_file_with(&Meta::default());

        assert!(!attrs.contains_key(SDK_VERSION_ATTR));
        assert!(!attrs.contains_key(SDK_GIT_COMMIT_ATTR));
        assert!(!attrs.contains_key(SDK_COMMIT_TIME_ATTR));
    }
}
