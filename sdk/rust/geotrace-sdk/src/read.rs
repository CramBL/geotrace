use std::collections::{BTreeMap, HashSet};
use std::mem;
use std::path::Path;

use geotrace_sdk_units::{ChannelUnit, snr};
use hdf5_pure::{
    AttrValue, Dataset, Datatype, DatatypeByteOrder, FixedPointType, FloatingPointType,
};
use jiff::Timestamp;
use strum::IntoEnumIterator as _;

use crate::builder::ABSENT_TIMESTAMP_MICROS;
use crate::bundled_log::BundledLog;
use crate::error::{Error, FieldLocation};
use crate::fixed_width_string::{
    AnnotationField, ColorHexField, FixedWidthString, FixedWidthStringError, IconNameField,
    MarkerLabelField, VariantPathField,
};
use crate::format_version::{NAVIGATION_TIME_CONSISTENCY_MIN_VERSION, SUPPORTED_FORMAT_VERSIONS};
use crate::provenance;
use crate::size_checked_file::{ColumnContext, SizeCheckedFile, SizeCheckedGroup};
use crate::types::{
    Annotation, AnnotationIcon, Channel, Constellation, DebugTimeRepair, DebugTimeRepairTag,
    EventMarkerColor, EventMarkerIconChoice, EventMarkerPoint, EventMarkerStyle, EventTime, Marker,
    Meta, NavFile, NavFileOpenMode, NavFix, NavFixTime, NavPoint, RecordedFixTimestamps, Satellite,
    SatelliteReport, TravelMode,
};
use crate::write;
use crate::{
    Angle, BootTime, PositionProvenance, SatelliteEvidence, SolutionDimension, SolutionMethod,
    SolutionState, Velocity,
};

pub(crate) fn parse_hdf5(bytes: Vec<u8>, mode: NavFileOpenMode) -> Result<NavFile, Error> {
    let file = SizeCheckedFile::from_bytes(bytes)?;
    let root = file.root();

    let attrs = root.decodable_attrs()?;
    let version = match attrs.get("geotrace_version").and_then(AttrValue::as_str) {
        Some(v) => v.to_owned(),
        None => {
            return Err(Error::UnsupportedVersion {
                version: "<missing>".into(),
            });
        }
    };
    let Some(version_number) = version
        .parse::<u32>()
        .ok()
        .filter(|number| SUPPORTED_FORMAT_VERSIONS.contains(number))
    else {
        return Err(Error::UnsupportedVersion { version });
    };

    let meta = read_meta(&attrs);
    let mut nav_points = read_nav_points(&file, version_number)?;
    if !(version_number == 3 && crate::satellite_codec::read(&file, &mut nav_points)?) {
        nav_points = attach_satellite_data(nav_points, &file)?;
    }
    let markers = read_markers(&file)?;
    let event_markers = read_event_markers(&file)?;
    let event_marker_styles = read_event_marker_styles(&file)?;
    let channels = read_channels(&file)?;
    let bundled_logs = read_bundled_logs(&file)?;
    let debug_time_repair = read_debug_time_repair_tag(
        &attrs,
        write::APPLIED_DEBUG_TIME_REPAIR_BACKWARD_JUMP_THRESHOLD_US_ATTR,
    )
    .map(DebugTimeRepairTag::Applied)
    .or_else(|| {
        read_debug_time_repair_tag(
            &attrs,
            write::DEBUG_TIME_REPAIR_BACKWARD_JUMP_THRESHOLD_US_ATTR,
        )
        .map(DebugTimeRepairTag::Pending)
    });

    let mut nav_file = NavFile {
        meta,
        debug_time_repair,
        nav_points,
        markers,
        event_markers,
        event_marker_styles,
        channels,
        bundled_logs,
    };
    let repair = match (mode, debug_time_repair) {
        (NavFileOpenMode::Regular, Some(DebugTimeRepairTag::Pending(repair))) => Some(repair),
        (NavFileOpenMode::Regular, _) => None,
        (NavFileOpenMode::DebugTimeRepair(repair), Some(DebugTimeRepairTag::Applied(applied)))
            if repair == applied =>
        {
            None
        }
        (NavFileOpenMode::DebugTimeRepair(repair), _) => Some(repair),
    };
    if let Some(repair) = repair {
        crate::time_repair::repair_repeated_time_spans(&mut nav_file, repair)?;
        if matches!(debug_time_repair, Some(DebugTimeRepairTag::Applied(_))) {
            nav_file.set_applied_debug_time_repair_tag(repair);
        }
    }
    Ok(nav_file)
}

fn read_debug_time_repair_tag(
    attrs: &BTreeMap<String, AttrValue>,
    name: &str,
) -> Option<DebugTimeRepair> {
    let value = attrs.get(name)?;
    let Some(micros) = value.as_i64() else {
        log::warn!("debug time repair tag ignored: {name:?} is not an integer",);
        return None;
    };
    let tag = DebugTimeRepair::from_threshold_micros(micros);
    if tag.is_none() {
        log::warn!("debug time repair tag ignored: threshold must be positive");
    }
    tag
}

fn read_meta(attrs: &BTreeMap<String, AttrValue>) -> Meta {
    Meta {
        title: string_attr(attrs, "meta_title"),
        device: string_attr(attrs, "meta_device"),
        notes: string_attr(attrs, "meta_notes"),
        identity: string_attr(attrs, "meta_identity"),
        travel_mode: string_attr(attrs, "meta_travel_mode").map(|raw| {
            let mode = TravelMode::from_lower_case(&raw);
            if matches!(mode, TravelMode::Unknown(_)) {
                log::warn!("unknown meta_travel_mode value {raw:?}, preserving it as-is");
            }
            mode
        }),
        sdk_version: string_attr(attrs, provenance::SDK_VERSION_ATTR),
        sdk_git_commit: string_attr(attrs, provenance::SDK_GIT_COMMIT_ATTR),
        sdk_commit_time: string_attr(attrs, provenance::SDK_COMMIT_TIME_ATTR)
            .and_then(|raw| provenance::parse_rfc3339("the sdk_commit_time attribute", &raw)),
    }
}

fn string_attr(attrs: &BTreeMap<String, AttrValue>, key: &str) -> Option<String> {
    attrs
        .get(key)
        .and_then(AttrValue::as_str)
        .map(str::to_owned)
}

fn f64_attr(attrs: &BTreeMap<String, AttrValue>, key: &str) -> Option<f64> {
    attrs.get(key).and_then(AttrValue::as_f64)
}

fn string_array_attr(attrs: &BTreeMap<String, AttrValue>, key: &str) -> Option<Vec<String>> {
    attrs
        .get(key)
        .and_then(AttrValue::as_strings)
        .map(<[String]>::to_vec)
}

/// Read the boot readings of a group that stores one reading per row.
pub(crate) fn read_boot_times(
    group: &SizeCheckedGroup,
    context: &ColumnContext,
    rows: usize,
) -> Result<Vec<Option<BootTime>>, Error> {
    let Some(column) =
        group.optional_typed_column(context, "boot_time_us", rows, &BOOT_TIME_DATATYPE)?
    else {
        return Ok(vec![None; rows]);
    };
    Ok(column
        .read::<u64>()?
        .into_iter()
        .map(|value| BootTime::from_micros(value).ok())
        .collect())
}

/// A navigation column the reader requires, with the error its absence
/// produces.
fn navigation_column(
    group: &SizeCheckedGroup,
    dataset: &'static str,
    rows: usize,
    expected_datatype: &Datatype,
) -> Result<Dataset, Error> {
    group
        .optional_typed_column(&ColumnContext::Navigation, dataset, rows, expected_datatype)?
        .ok_or(Error::MissingNavigationColumn { dataset })
}

fn read_nav_points(file: &SizeCheckedFile, version: u32) -> Result<Vec<NavPoint>, Error> {
    let grp = file.group("nav_points")?;

    let times = grp.dataset("time")?.read::<i64>()?;
    let lats = grp.dataset("lat")?.read::<f64>()?;
    let lons = grp.dataset("lon")?.read::<f64>()?;
    let headings = grp.dataset("heading")?.read::<f64>()?;
    let speeds = grp.dataset("speed_mps")?.read::<f64>()?;

    // Version 1 has one time axis, interpreted as receiver time.
    let gps_times: Vec<u64> = match grp.optional_dataset("gps_time_us")? {
        Some(ds) => ds.read::<u64>()?,
        None => times.iter().map(|&us| us.cast_unsigned()).collect(),
    };
    // `sys_time_us` and `eph_m` are absent in older files.
    let sys_times: Vec<u64> = match grp.optional_dataset("sys_time_us")? {
        Some(ds) => ds.read::<u64>()?,
        None => vec![ABSENT_TIMESTAMP_MICROS; times.len()],
    };
    let ephs: Vec<f64> = match grp.optional_dataset("eph_m")? {
        Some(ds) => ds.read::<f64>()?,
        None => vec![f64::NAN; times.len()],
    };

    let n = times.len();
    check_len("nav_points", "gps_time_us", n, gps_times.len())?;
    check_len("nav_points", "sys_time_us", n, sys_times.len())?;
    check_len("nav_points", "lat", n, lats.len())?;
    check_len("nav_points", "lon", n, lons.len())?;
    check_len("nav_points", "heading", n, headings.len())?;
    check_len("nav_points", "speed_mps", n, speeds.len())?;
    check_len("nav_points", "eph_m", n, ephs.len())?;

    let mut nav_points = gps_times
        .iter()
        .zip(lats.iter())
        .zip(lons.iter())
        .zip(headings.iter())
        .zip(speeds.iter())
        .zip(sys_times.iter())
        .zip(ephs.iter())
        .zip(times.iter())
        .enumerate()
        .map(
            |(
                record,
                (
                    (
                        (
                            ((((gps_time_us, lat_deg), lon_deg), heading_deg), speed_mps),
                            sys_time_us,
                        ),
                        eph_val,
                    ),
                    stored_time_us,
                ),
            )| {
                let recorded = RecordedFixTimestamps {
                    gps: decode_optional_timestamp(
                        FieldLocation {
                            group: "nav_points",
                            dataset: "gps_time_us",
                        },
                        record,
                        *gps_time_us,
                    )?,
                    sys: decode_optional_timestamp(
                        FieldLocation {
                            group: "nav_points",
                            dataset: "sys_time_us",
                        },
                        record,
                        *sys_time_us,
                    )?,
                };
                let Some(time) = NavFixTime::from_recorded(recorded) else {
                    return Err(Error::FixWithoutTimestamp { record });
                };
                let effective_time_us = time.effective().as_microsecond();
                if version >= NAVIGATION_TIME_CONSISTENCY_MIN_VERSION
                    && *stored_time_us != effective_time_us
                {
                    return Err(Error::NavigationTimeMismatch {
                        record,
                        stored_time_us: *stored_time_us,
                        effective_time_us,
                    });
                }
                Ok(NavPoint::from_legacy(
                    NavFix {
                        time,
                        boot_time: None,
                        lat: Angle::degrees(*lat_deg),
                        lon: Angle::degrees(*lon_deg),
                        heading: if heading_deg.is_nan() {
                            None
                        } else {
                            Some(Angle::degrees(*heading_deg))
                        },
                        speed: if speed_mps.is_nan() {
                            None
                        } else {
                            Some(Velocity::meter_per_second(*speed_mps))
                        },
                        eph_m: if eph_val.is_nan() {
                            None
                        } else {
                            Some(*eph_val)
                        },
                        state: None,
                        method: None,
                        dimension: None,
                        used_count: None,
                        hdop: None,
                        vdop: None,
                        pdop: None,
                        position_provenance: None,
                    },
                    None,
                ))
            },
        )
        .collect::<Result<Vec<NavPoint>, Error>>()?;

    let boot_times = read_boot_times(&grp, &ColumnContext::Navigation, nav_points.len())?;
    for (point, boot_time) in nav_points.iter_mut().zip(boot_times) {
        point.fix.boot_time = boot_time;
    }
    if version == 3 {
        read_navigation_metadata(&grp, &mut nav_points)?;
    }
    Ok(nav_points)
}

fn read_navigation_metadata(
    group: &SizeCheckedGroup,
    points: &mut [NavPoint],
) -> Result<(), Error> {
    let values =
        navigation_column(group, "state", points.len(), &NAVIGATION_TAG_DATATYPE)?.read::<u8>()?;
    for (record, (point, code)) in points.iter_mut().zip(values).enumerate() {
        point.fix.state = SolutionState::from_optional_wire_code(code, record)?;
    }
    let values =
        navigation_column(group, "method", points.len(), &NAVIGATION_TAG_DATATYPE)?.read::<u8>()?;
    for (record, (point, code)) in points.iter_mut().zip(values).enumerate() {
        point.fix.method = SolutionMethod::from_optional_wire_code(code, record)?;
    }
    let values = navigation_column(group, "dimension", points.len(), &NAVIGATION_TAG_DATATYPE)?
        .read::<u8>()?;
    for (record, (point, code)) in points.iter_mut().zip(values).enumerate() {
        point.fix.dimension = SolutionDimension::from_optional_wire_code(code, record)?;
    }
    let values = navigation_column(
        group,
        "position_provenance",
        points.len(),
        &NAVIGATION_TAG_DATATYPE,
    )?
    .read::<u8>()?;
    for (record, (point, code)) in points.iter_mut().zip(values).enumerate() {
        point.fix.position_provenance = PositionProvenance::from_optional_wire_code(code, record)?;
    }
    let counts = navigation_column(
        group,
        "used_count",
        points.len(),
        &NAVIGATION_COUNT_DATATYPE,
    )?
    .read::<u32>()?;
    let presence = navigation_column(
        group,
        "used_count_present",
        points.len(),
        &NAVIGATION_TAG_DATATYPE,
    )?
    .read::<u8>()?;
    for (record, ((point, count), present)) in
        points.iter_mut().zip(counts).zip(presence).enumerate()
    {
        point.fix.used_count = match present {
            0 => None,
            1 => Some(count),
            code => {
                return Err(Error::InvalidNavigationTag {
                    dataset: "used_count_present",
                    record,
                    code,
                });
            }
        };
    }
    let values =
        navigation_column(group, "hdop", points.len(), &NAVIGATION_DOP_DATATYPE)?.read::<f64>()?;
    for (point, value) in points.iter_mut().zip(values) {
        point.fix.hdop = (!value.is_nan()).then_some(value);
    }
    let values =
        navigation_column(group, "vdop", points.len(), &NAVIGATION_DOP_DATATYPE)?.read::<f64>()?;
    for (point, value) in points.iter_mut().zip(values) {
        point.fix.vdop = (!value.is_nan()).then_some(value);
    }
    let values =
        navigation_column(group, "pdop", points.len(), &NAVIGATION_DOP_DATATYPE)?.read::<f64>()?;
    for (point, value) in points.iter_mut().zip(values) {
        point.fix.pdop = (!value.is_nan()).then_some(value);
    }
    Ok(())
}

fn attach_satellite_data(
    mut nav_points: Vec<NavPoint>,
    file: &SizeCheckedFile,
) -> Result<Vec<NavPoint>, Error> {
    let Some(sat_grp) = file.optional_group("sat_reports")? else {
        if file.optional_group("tracked_sats")?.is_some() {
            return Err(Error::MissingSatelliteGroup {
                group: "sat_reports",
            });
        }
        return Ok(nav_points);
    };

    let nav_point_idx = sat_grp.dataset("nav_point_idx")?.read::<u64>()?;
    let r = nav_point_idx.len();

    // v2: `gps_time_us` and `sys_time_us`, both u64 with `u64::MAX` for absent.
    // v1: a single `time` dataset, which the reader treats as the receiver's
    // timestamp, with no host timestamp.
    let (report_gps_times, report_sys_times): (Vec<u64>, Vec<u64>) =
        match sat_grp.optional_dataset("gps_time_us")? {
            Some(ds) => {
                let gps = ds.read::<u64>()?;
                check_len("sat_reports", "gps_time_us", r, gps.len())?;
                let sys = match sat_grp.optional_dataset("sys_time_us")? {
                    Some(ds) => {
                        let sys = ds.read::<u64>()?;
                        check_len("sat_reports", "sys_time_us", r, sys.len())?;
                        sys
                    }
                    None => vec![ABSENT_TIMESTAMP_MICROS; r],
                };
                (gps, sys)
            }
            None => {
                let times = sat_grp.dataset("time")?.read::<i64>()?;
                check_len("sat_reports", "time", r, times.len())?;
                let gps = times.iter().map(|&us| us.cast_unsigned()).collect();
                (gps, vec![ABSENT_TIMESTAMP_MICROS; r])
            }
        };

    let ts_grp = file.group("tracked_sats")?;
    let ts_rep_idx = ts_grp.dataset("sat_report_idx")?.read::<u64>()?;
    let ts_constellation = ts_grp.dataset("constellation")?.read::<u8>()?;
    let ts_prn = ts_grp.dataset("prn")?.read::<u32>()?;
    let ts_in_fix = ts_grp.dataset("in_fix")?.read::<u8>()?;
    let ts_elevation = ts_grp.dataset("elevation")?.read::<f32>()?;
    let ts_azimuth = ts_grp.dataset("azimuth")?.read::<f32>()?;
    let ts_snr = ts_grp.dataset("snr")?.read::<f32>()?;

    let tracked_rows = ts_rep_idx.len();
    check_len(
        "tracked_sats",
        "constellation",
        tracked_rows,
        ts_constellation.len(),
    )?;
    check_len("tracked_sats", "prn", tracked_rows, ts_prn.len())?;
    check_len("tracked_sats", "in_fix", tracked_rows, ts_in_fix.len())?;
    check_len(
        "tracked_sats",
        "elevation",
        tracked_rows,
        ts_elevation.len(),
    )?;
    check_len("tracked_sats", "azimuth", tracked_rows, ts_azimuth.len())?;
    check_len("tracked_sats", "snr", tracked_rows, ts_snr.len())?;

    let mut tracked_by_report: Vec<Vec<Satellite>> = count_rows_per_slot(&ts_rep_idx, r)
        .into_iter()
        .map(Vec::with_capacity)
        .collect();
    for (record, (&rep_idx, constellation_code, &prn, &in_fix, &elevation, &azimuth, &snr)) in
        ts_rep_idx
            .iter()
            .zip(ts_constellation.iter())
            .zip(ts_prn.iter())
            .zip(ts_in_fix.iter())
            .zip(ts_elevation.iter())
            .zip(ts_azimuth.iter())
            .zip(ts_snr.iter())
            .map(|((((((a, b), c), d), e), f), g)| (a, b, c, d, e, f, g))
            .enumerate()
    {
        let constellation = write::decode_tracked_constellation(*constellation_code)?;
        let sat = Satellite {
            constellation,
            prn,
            in_fix: in_fix != 0,
            elevation: opt_f32(elevation),
            azimuth: opt_f32(azimuth),
            snr: opt_f32(snr),
        };
        row_addressed_by_index(
            &mut tracked_by_report,
            "sat_reports",
            FieldLocation {
                group: "tracked_sats",
                dataset: "sat_report_idx",
            },
            record,
            rep_idx,
        )?
        .push(sat);
    }

    let mut attached_by_point = Vec::with_capacity(nav_points.len());
    attached_by_point.resize_with(nav_points.len(), AttachedPointSatellites::default);
    for (report, (((np_idx, gps_us), sys_us), tracked)) in nav_point_idx
        .into_iter()
        .zip(report_gps_times)
        .zip(report_sys_times)
        .zip(tracked_by_report)
        .enumerate()
    {
        let recorded = RecordedFixTimestamps {
            gps: decode_optional_timestamp(
                FieldLocation {
                    group: "sat_reports",
                    dataset: "gps_time_us",
                },
                report,
                gps_us,
            )?,
            sys: decode_optional_timestamp(
                FieldLocation {
                    group: "sat_reports",
                    dataset: "sys_time_us",
                },
                report,
                sys_us,
            )?,
        };
        let Some(time) = NavFixTime::from_recorded(recorded) else {
            return Err(Error::ReportWithoutTimestamp { report });
        };
        let slot = row_addressed_by_index(
            &mut attached_by_point,
            "nav_points",
            FieldLocation {
                group: "sat_reports",
                dataset: "nav_point_idx",
            },
            report,
            np_idx,
        )?;
        slot.push(SatelliteReport {
            time,
            boot_time: None,
            tracked,
        });
    }
    for (point, attached) in nav_points.iter_mut().zip(attached_by_point) {
        match attached {
            AttachedPointSatellites::Empty => {}
            AttachedPointSatellites::Multiple(evidence) => point.set_satellite_evidence(evidence),
            AttachedPointSatellites::Single(report) => point.set_legacy_satellites(report),
        }
    }

    Ok(nav_points)
}

#[derive(Default)]
enum AttachedPointSatellites {
    #[default]
    Empty,
    Multiple(SatelliteEvidence),
    Single(SatelliteReport),
}

impl AttachedPointSatellites {
    fn push(&mut self, report: SatelliteReport) {
        match self {
            Self::Empty => *self = Self::Single(report),
            Self::Single(_) => {
                let Self::Single(first) = mem::take(self) else {
                    return;
                };
                let mut evidence = SatelliteEvidence::from(&first);
                let next = SatelliteEvidence::from(&report);
                evidence.usage.extend(next.usage);
                evidence.observations.extend(next.observations);
                *self = Self::Multiple(evidence);
            }
            Self::Multiple(evidence) => {
                let next = SatelliteEvidence::from(&report);
                evidence.usage.extend(next.usage);
                evidence.observations.extend(next.observations);
            }
        }
    }
}

fn read_markers(file: &SizeCheckedFile) -> Result<Vec<Marker>, Error> {
    let Some(grp) = file.optional_group("markers")? else {
        return Ok(Vec::new());
    };

    let times = grp.dataset("time")?.read::<i64>()?;
    let lats = grp.dataset("lat")?.read::<f64>()?;
    let lons = grp.dataset("lon")?.read::<f64>()?;
    let icons = grp.dataset("icon")?.read::<u8>()?;
    let label_flat = grp.dataset("label")?.read::<u8>()?;

    let k = times.len();
    check_len("markers", "lat", k, lats.len())?;
    check_len("markers", "lon", k, lons.len())?;
    check_len("markers", "icon", k, icons.len())?;
    check_len("markers", "label", k * 256, label_flat.len())?;

    let mut markers = Vec::with_capacity(k);
    for (record, ((((time_us, lat_deg), lon_deg), icon_code), label_row)) in times
        .iter()
        .zip(lats.iter())
        .zip(lons.iter())
        .zip(icons.iter())
        .zip(label_flat.chunks(256))
        .enumerate()
    {
        let label: MarkerLabelField = decode_field_row(
            FieldLocation {
                group: "markers",
                dataset: "label",
            },
            label_row,
        )?;
        let icon = AnnotationIcon::from_wire_code(*icon_code);
        if let AnnotationIcon::Unrecognized(code) = icon {
            log::warn!("unrecognized markers/icon code {code}, preserving it as-is");
        }
        markers.push(Marker {
            annotation: Annotation {
                time: decode_timestamp(
                    FieldLocation {
                        group: "markers",
                        dataset: "time",
                    },
                    record,
                    *time_us,
                )?,
                label: label.into_string_unless_empty(),
                icon,
            },
            lat: Angle::degrees(*lat_deg),
            lon: Angle::degrees(*lon_deg),
        });
    }

    Ok(markers)
}

struct EventMarkerRow<'a> {
    record: usize,
    sys_time_us: u64,
    boot_time: Option<BootTime>,
    lat_deg: f64,
    lon_deg: f64,
    variant_path_row: &'a [u8],
    annotation_row: &'a [u8],
}

impl EventMarkerRow<'_> {
    fn decode(self) -> Result<EventMarkerPoint, Error> {
        let variant_path: VariantPathField = decode_field_row(
            FieldLocation {
                group: "event_markers",
                dataset: "variant_path",
            },
            self.variant_path_row,
        )?;
        let annotation: AnnotationField = decode_field_row(
            FieldLocation {
                group: "event_markers",
                dataset: "annotation",
            },
            self.annotation_row,
        )?;
        let Some(sys_time) = decode_optional_timestamp(
            FieldLocation {
                group: "event_markers",
                dataset: "sys_time_us",
            },
            self.record,
            self.sys_time_us,
        )?
        else {
            return Err(Error::EventMarkerWithoutTimestamp {
                record: self.record,
            });
        };
        let Some(variant_path) = variant_path.into_string_unless_empty() else {
            return Err(Error::EmptyField {
                group: "event_markers",
                dataset: "variant_path",
                record: self.record,
            });
        };
        Ok(EventMarkerPoint {
            variant_path,
            time: EventTime {
                sys_time,
                boot_time: self.boot_time,
            },
            lat: Angle::degrees(self.lat_deg),
            lon: Angle::degrees(self.lon_deg),
            annotation: annotation.into_string_unless_empty(),
        })
    }
}

fn read_event_markers(file: &SizeCheckedFile) -> Result<Vec<EventMarkerPoint>, Error> {
    let Some(grp) = file.optional_group("event_markers")? else {
        return Ok(Vec::new());
    };

    let sys_times = grp.dataset("sys_time_us")?.read::<u64>()?;
    let lats = grp.dataset("lat")?.read::<f64>()?;
    let lons = grp.dataset("lon")?.read::<f64>()?;
    let vp_flat = grp.dataset("variant_path")?.read::<u8>()?;
    let ann_flat = grp.dataset("annotation")?.read::<u8>()?;

    let n = sys_times.len();
    check_len("event_markers", "lat", n, lats.len())?;
    check_len("event_markers", "lon", n, lons.len())?;
    check_len("event_markers", "variant_path", n * 256, vp_flat.len())?;
    check_len("event_markers", "annotation", n * 512, ann_flat.len())?;

    let boot_times = read_boot_times(&grp, &ColumnContext::EventMarker, n)?;

    let mut markers = Vec::with_capacity(n);
    for (record, (((((sys_time_us, lat_deg), lon_deg), boot_time), vp_row), ann_row)) in sys_times
        .iter()
        .zip(lats.iter())
        .zip(lons.iter())
        .zip(boot_times.iter())
        .zip(vp_flat.chunks(256))
        .zip(ann_flat.chunks(512))
        .enumerate()
    {
        markers.push(
            EventMarkerRow {
                record,
                sys_time_us: *sys_time_us,
                boot_time: *boot_time,
                lat_deg: *lat_deg,
                lon_deg: *lon_deg,
                variant_path_row: vp_row,
                annotation_row: ann_row,
            }
            .decode()?,
        );
    }

    Ok(markers)
}

fn read_event_marker_styles(file: &SizeCheckedFile) -> Result<Vec<EventMarkerStyle>, Error> {
    let Some(grp) = file.optional_group("event_marker_styles")? else {
        return Ok(Vec::new());
    };

    let vp_flat = grp.dataset("variant_path")?.read::<u8>()?;
    let icon_flat = grp.dataset("icon_name")?.read::<u8>()?;
    let color_flat = grp.dataset("color_hex")?.read::<u8>()?;

    let m = vp_flat.len() / STYLE_VARIANT_PATH_ROW_BYTES;
    check_len("event_marker_styles", "icon_name", m * 32, icon_flat.len())?;
    check_len("event_marker_styles", "color_hex", m * 8, color_flat.len())?;
    check_len(
        "event_marker_styles",
        "variant_path",
        m * STYLE_VARIANT_PATH_ROW_BYTES,
        vp_flat.len(),
    )?;

    let mut styles = Vec::with_capacity(m);
    for (record, ((vp_row, icon_row), color_row)) in vp_flat
        .chunks(STYLE_VARIANT_PATH_ROW_BYTES)
        .zip(icon_flat.chunks(32))
        .zip(color_flat.chunks(8))
        .enumerate()
    {
        let variant_path: VariantPathField = decode_field_row(
            FieldLocation {
                group: "event_marker_styles",
                dataset: "variant_path",
            },
            vp_row,
        )?;
        let icon_name: IconNameField = decode_field_row(
            FieldLocation {
                group: "event_marker_styles",
                dataset: "icon_name",
            },
            icon_row,
        )?;
        let color_hex: ColorHexField = decode_field_row(
            FieldLocation {
                group: "event_marker_styles",
                dataset: "color_hex",
            },
            color_row,
        )?;
        let Some(variant_path) = variant_path.into_string_unless_empty() else {
            return Err(Error::EmptyField {
                group: "event_marker_styles",
                dataset: "variant_path",
                record,
            });
        };
        let icon = EventMarkerIconChoice::from_wire_name(icon_name);
        if let EventMarkerIconChoice::Unrecognized(name) = &icon {
            log::warn!(
                "unrecognized event_marker_styles/icon_name value {name:?}, preserving it as-is"
            );
        }
        let color = EventMarkerColor::from_wire_value(color_hex);
        if let EventMarkerColor::Unrecognized(value) = &color {
            log::warn!(
                "unrecognized event_marker_styles/color_hex value {value:?}, preserving it as-is"
            );
        }
        styles.push(EventMarkerStyle {
            variant_path,
            icon,
            color,
        });
    }

    Ok(styles)
}

/// Read ad-hoc channels from `channels/<name>/`. Absent in files written before
/// channels existed, in which case there are simply none. Channels are returned
/// sorted by name for a deterministic order independent of how the producer
/// added them.
fn read_channels(file: &SizeCheckedFile) -> Result<Vec<Channel>, Error> {
    let Some(root) = file.optional_group("channels")? else {
        return Ok(Vec::new());
    };

    let mut channels = Vec::new();
    for name in root.groups()? {
        let grp = root.group(&name)?;
        let attrs = grp.decodable_attrs()?;

        let time_dataset = grp.dataset("time")?;
        let times_us = time_dataset.read::<i64>()?;
        let value_dataset = grp.dataset("value")?;
        let values = value_dataset.read::<f64>()?;
        let components = string_array_attr(&attrs, "components").unwrap_or_default();
        let columns = components.len().max(1);
        let expected = times_us
            .len()
            .checked_mul(columns)
            .ok_or(Error::ShapeMismatch {
                group: "channels",
                dataset: "value",
                expected: usize::MAX,
                actual: values.len(),
            })?;
        check_len("channels", "value", expected, values.len())?;

        let expected_shape = if components.is_empty() {
            vec![times_us.len() as u64]
        } else {
            vec![times_us.len() as u64, columns as u64]
        };
        let actual_shape = value_dataset.shape()?;
        if actual_shape != expected_shape {
            return Err(Error::InvalidDatasetShape {
                group: format!("channels/{name}"),
                dataset: "value",
                expected: expected_shape,
                actual: actual_shape,
            });
        }

        let expected_shape = vec![times_us.len() as u64];
        let actual_shape = time_dataset.shape()?;
        if actual_shape != expected_shape {
            return Err(Error::InvalidDatasetShape {
                group: format!("channels/{name}"),
                dataset: "time",
                expected: expected_shape,
                actual: actual_shape,
            });
        }

        let times = times_us
            .into_iter()
            .enumerate()
            .map(|(record, us)| {
                decode_timestamp(
                    FieldLocation {
                        group: "channels",
                        dataset: "time",
                    },
                    record,
                    us,
                )
            })
            .collect::<Result<Vec<Timestamp>, Error>>()?;

        let boot_times = read_boot_times(&grp, &ColumnContext::Channel(name.clone()), times.len())?;

        channels.push(Channel {
            name,
            unit: string_attr(&attrs, "unit").map(ChannelUnit::from_file_label),
            period: f64_attr(&attrs, "period_deg").map(Angle::degrees),
            description: string_attr(&attrs, "description"),
            components,
            times,
            boot_times,
            values,
        });
    }
    channels.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(channels)
}

fn read_bundled_logs(file: &SizeCheckedFile) -> Result<Vec<BundledLog>, Error> {
    let Some(root) = file.optional_group("logs")? else {
        return Ok(Vec::new());
    };

    let mut bundled_logs = Vec::new();
    for name in root.groups()? {
        let grp = root.group(&name)?;
        let dataset = grp
            .optional_dataset("text")?
            .ok_or_else(|| Error::MissingBundledLogDataset { name: name.clone() })?;
        let shape = dataset.shape()?;
        if shape.len() != 1 {
            return Err(Error::InvalidBundledLogShape {
                name,
                actual: shape,
            });
        }
        let bytes = dataset.read::<u8>()?;
        bundled_logs.push(BundledLog::from_utf8_bytes(name, &bytes)?);
    }
    bundled_logs.sort_by(|a, b| a.name().cmp(b.name()));
    Ok(bundled_logs)
}

pub(crate) fn count_rows_per_slot(indices: &[u64], slot_count: usize) -> Vec<usize> {
    let mut counts = vec![0_usize; slot_count];
    for &index in indices {
        if let Ok(slot) = usize::try_from(index)
            && let Some(count) = counts.get_mut(slot)
        {
            *count += 1;
        }
    }
    counts
}

/// The row of `table` that `index` addresses, or [`Error::IndexPastTable`]
/// where `index` is past its end. `index_location` is the group and dataset
/// `index` was read from.
pub(crate) fn row_addressed_by_index<'a, T>(
    table: &'a mut [T],
    table_name: &'static str,
    index_location: FieldLocation,
    record: usize,
    index: u64,
) -> Result<&'a mut T, Error> {
    let table_len = table.len();
    usize::try_from(index)
        .ok()
        .and_then(|row| table.get_mut(row))
        .ok_or(Error::IndexPastTable {
            group: index_location.group,
            dataset: index_location.dataset,
            record,
            index,
            table: table_name,
            table_len,
        })
}

fn decode_timestamp(
    location: FieldLocation,
    record: usize,
    micros: i64,
) -> Result<Timestamp, Error> {
    Timestamp::from_microsecond(micros)
        .ok()
        .ok_or(Error::TimestampOutOfRange {
            group: location.group,
            dataset: location.dataset,
            record,
            micros,
        })
}

/// [`ABSENT_TIMESTAMP_MICROS`] decodes to `None`.
pub(crate) fn decode_optional_timestamp(
    location: FieldLocation,
    record: usize,
    stored: u64,
) -> Result<Option<Timestamp>, Error> {
    if stored == ABSENT_TIMESTAMP_MICROS {
        return Ok(None);
    }
    decode_timestamp(location, record, stored.cast_signed()).map(Some)
}

fn decode_field_row<const ROW_BYTES: usize>(
    location: FieldLocation,
    row: &[u8],
) -> Result<FixedWidthString<ROW_BYTES>, Error> {
    FixedWidthString::decode_row(row).map_err(|source| Error::UnreadableField {
        group: location.group,
        dataset: location.dataset,
        source,
    })
}

fn check_len(
    group: &'static str,
    dataset: &'static str,
    expected: usize,
    actual: usize,
) -> Result<(), Error> {
    if actual == expected {
        Ok(())
    } else {
        Err(Error::ShapeMismatch {
            group,
            dataset,
            expected,
            actual,
        })
    }
}

fn opt_f32(v: f32) -> Option<f32> {
    if v.is_nan() { None } else { Some(v) }
}

/// One row of a fixed-width string dataset: its value, or the error
/// [`FixedWidthString::decode_row`] gives for it. [`NavFile::read`] reports
/// that same error as [`Error::UnreadableField`]. `inspect` lists the row and
/// prints the rest of the summary.
type FieldRow<F> = Result<F, FixedWidthStringError>;

pub(crate) fn inspect_path(path: &Path) -> Result<String, Error> {
    use std::fmt::Write as _;

    let file = SizeCheckedFile::open(path)?;
    let root = file.root();
    let attrs = root.decodable_attrs()?;

    let mut out = String::new();
    let sep = "─".repeat(60);

    let version = attrs
        .get("geotrace_version")
        .and_then(AttrValue::as_str)
        .unwrap_or("<unknown>");
    writeln!(out, "GeoTrace Data File - version {version}").ok();
    writeln!(out, "{sep}").ok();

    inspect_metadata(&attrs, &mut out);
    writeln!(out).ok();
    let nav_points = inspect_nav_points(&file, &mut out);
    if nav_points > 0 {
        inspect_navigation_metadata(&file, version, &mut out);
    }
    writeln!(out).ok();
    let mut evidence_points =
        read_nav_points(&file, version.parse().unwrap_or(0)).unwrap_or_default();
    if !crate::satellite_codec::inspect(&file, &mut evidence_points, &mut out) {
        inspect_satellite_reports(&file, nav_points, &mut out);
    }
    writeln!(out).ok();
    inspect_markers(&file, &mut out);
    writeln!(out).ok();
    inspect_event_markers(&file, &mut out);
    writeln!(out).ok();
    inspect_event_marker_styles(&file, &mut out);
    writeln!(out).ok();
    inspect_channels(&file, &mut out);
    writeln!(out, "{sep}").ok();

    Ok(out)
}

fn inspect_metadata(attrs: &BTreeMap<String, AttrValue>, out: &mut String) {
    use std::fmt::Write as _;

    writeln!(out, "Metadata").ok();

    let quoted = |key| string_attr(attrs, key).map(|value| format!("{value:?}"));
    let bare = |key| string_attr(attrs, key);
    let fields = [
        ("title", quoted("meta_title")),
        ("device", quoted("meta_device")),
        ("notes", quoted("meta_notes")),
        ("identity", quoted("meta_identity")),
        ("travel mode", bare("meta_travel_mode")),
        ("sdk version", bare(provenance::SDK_VERSION_ATTR)),
        ("sdk commit", bare(provenance::SDK_GIT_COMMIT_ATTR)),
        ("sdk commit time", bare(provenance::SDK_COMMIT_TIME_ATTR)),
    ];

    let mut present = fields
        .iter()
        .filter_map(|(label, value)| value.as_deref().map(|value| (label, value)))
        .peekable();
    if present.peek().is_none() {
        writeln!(out, "  {ABSENT_VALUE}").ok();
        return;
    }
    for (label, value) in present {
        writeln!(out, "  {label:<15}: {value}").ok();
    }
}

fn inspect_nav_points(file: &SizeCheckedFile, out: &mut String) -> u64 {
    use std::fmt::Write as _;

    let Ok(grp) = file.group("nav_points") else {
        writeln!(out, "{:<24}0 records", "Nav Points").ok();
        return 0;
    };

    let n = dataset_rows(&grp, "time");

    writeln!(out, "{:<24}{} records", "Nav Points", fmt_count(n)).ok();

    if n == 0 {
        return 0;
    }

    if let Some(times) = grp
        .dataset("time")
        .ok()
        .and_then(|ds| ds.read::<i64>().ok())
        && let Some((first, last)) = first_and_last_time(&times)
    {
        writeln!(
            out,
            "  {:<22}{} → {}",
            "time",
            first.strftime(TIME_FORMAT),
            last.strftime(TIME_FORMAT)
        )
        .ok();
    }

    for (label, ds_name, dec) in &[
        ("lat", "lat", 3usize),
        ("lon", "lon", 3),
        ("heading", "heading", 1),
    ] {
        if let Some(vals) = grp
            .dataset(ds_name)
            .ok()
            .and_then(|ds| ds.read::<f64>().ok())
        {
            let (mn, mx) = min_max_f64(&vals);
            writeln!(
                out,
                "  {:<22}{:.dec$}° – {:.dec$}°",
                label,
                mn,
                mx,
                dec = dec
            )
            .ok();
        }
    }

    if let Some(vals) = grp
        .dataset("speed_mps")
        .ok()
        .and_then(|ds| ds.read::<f64>().ok())
    {
        writeln!(
            out,
            "  {:<22}{}",
            "speed",
            MeasuredRange::of(vals.iter().copied()).line_value(" m/s")
        )
        .ok();
    }

    n
}

fn inspect_navigation_metadata(file: &SizeCheckedFile, version: &str, out: &mut String) {
    use std::fmt::Write as _;

    let points = match version
        .parse::<u32>()
        .map_err(|_parse_error| Error::UnsupportedVersion {
            version: version.into(),
        })
        .and_then(|version| read_nav_points(file, version))
    {
        Ok(points) => points,
        Err(error) => {
            writeln!(out, "  navigation metadata: {error}").ok();
            return;
        }
    };
    for (label, values) in [
        (
            "state",
            points
                .iter()
                .map(|p| p.fix.state.map(|v| format!("{v:?}")))
                .collect::<Vec<_>>(),
        ),
        (
            "method",
            points
                .iter()
                .map(|p| p.fix.method.map(|v| format!("{v:?}")))
                .collect(),
        ),
        (
            "dimension",
            points
                .iter()
                .map(|p| p.fix.dimension.map(|v| format!("{v:?}")))
                .collect(),
        ),
        (
            "position provenance",
            points
                .iter()
                .map(|p| p.fix.position_provenance.map(|v| format!("{v:?}")))
                .collect(),
        ),
    ] {
        let mut counts = BTreeMap::<String, usize>::new();
        for value in values {
            *counts
                .entry(value.unwrap_or_else(|| "unreported".into()))
                .or_default() += 1;
        }
        let counts = counts
            .iter()
            .map(|(value, count)| format!("{value}={count}"))
            .collect::<Vec<_>>()
            .join(", ");
        writeln!(out, "  {label:<22}{counts}").ok();
    }
    let count_present = points.iter().filter(|p| p.fix.used_count.is_some()).count();
    writeln!(
        out,
        "  {:<22}{count_present}/{} present",
        "used count presence",
        points.len()
    )
    .ok();
    for (label, values) in [
        (
            "used count",
            points
                .iter()
                .map(|p| p.fix.used_count.map_or(f64::NAN, f64::from))
                .collect::<Vec<_>>(),
        ),
        (
            "hdop",
            points
                .iter()
                .map(|p| p.fix.hdop.unwrap_or(f64::NAN))
                .collect(),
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
        writeln!(
            out,
            "  {label:<22}{}",
            MeasuredRange::of(values.into_iter()).line_value("")
        )
        .ok();
    }
}

fn inspect_satellite_reports(file: &SizeCheckedFile, n_nav_points: u64, out: &mut String) {
    use std::fmt::Write as _;

    let Ok(sat_grp) = file.group("sat_reports") else {
        writeln!(out, "{:<24}0 records", "Satellite Reports").ok();
        return;
    };

    // Counts `nav_point_idx`, the one name every version writes it under. The
    // time field is named `time` in v1 and `gps_time_us` in v2.
    let m = dataset_rows(&sat_grp, "nav_point_idx");

    if n_nav_points > 0 {
        writeln!(
            out,
            "{:<24}{} records  ({} / {} nav points have data)",
            "Satellite Reports",
            fmt_count(m),
            fmt_count(m),
            fmt_count(n_nav_points)
        )
        .ok();
    } else {
        writeln!(out, "{:<24}{} records", "Satellite Reports", fmt_count(m)).ok();
    }

    if m == 0 {
        return;
    }

    let tracked = file.group("tracked_sats").ok();
    let t = tracked
        .as_ref()
        .map_or(0, |grp| dataset_rows(grp, "sat_report_idx"));
    writeln!(
        out,
        "  {:<22}{} total  (avg {:.1} per report)",
        "Tracked satellites",
        fmt_count(t),
        t as f64 / m as f64
    )
    .ok();

    let Some(ts_grp) = tracked else {
        return;
    };

    let constellation_codes = ts_grp
        .dataset("constellation")
        .ok()
        .and_then(|ds| ds.read::<u8>().ok());
    if let Some(codes) = constellation_codes.as_deref() {
        let list = constellation_names(codes);
        if !list.is_empty() {
            writeln!(out, "    {:<20}{}", "constellations", list.join(", ")).ok();
        }
    }
    if let Some(codes) = constellation_codes.as_deref()
        && let Some(prns) = ts_grp
            .dataset("prn")
            .ok()
            .and_then(|ds| ds.read::<u32>().ok())
    {
        let distinct: HashSet<(u8, u32)> =
            codes.iter().copied().zip(prns.iter().copied()).collect();
        writeln!(
            out,
            "    {:<20}{}",
            "distinct satellites",
            fmt_count(distinct.len() as u64)
        )
        .ok();
    }

    for name in ["elevation", "azimuth"] {
        if let Some(degrees) = ts_grp
            .dataset(name)
            .ok()
            .and_then(|ds| ds.read::<f32>().ok())
        {
            writeln!(
                out,
                "    {:<20}{}",
                name,
                MeasuredRange::of(degrees.iter().copied().map(f64::from)).line_value("°")
            )
            .ok();
        }
    }

    if let Some(snr_values) = ts_grp
        .dataset("snr")
        .ok()
        .and_then(|ds| ds.read::<f32>().ok())
    {
        writeln!(
            out,
            "    {:<20}{}",
            "SNR",
            MeasuredRange::of(snr_values.iter().copied().map(f64::from)).line_value(" dB-Hz")
        )
        .ok();
        let no_data = snr_values
            .iter()
            .filter(|&&value| snr::is_no_data_sentinel(value))
            .count();
        if no_data > 0 {
            writeln!(
                out,
                "    {:<20}{} / {} readings at {:.0} dB-Hz",
                "no-data SNR",
                fmt_count(no_data as u64),
                fmt_count(snr_values.len() as u64),
                snr::NO_DATA_SENTINEL_DB_HZ
            )
            .ok();
        }
    }

    if let Some(in_fix_vals) = ts_grp
        .dataset("in_fix")
        .ok()
        .and_then(|ds| ds.read::<u8>().ok())
    {
        let fix_count: u64 = in_fix_vals.iter().filter(|&&v| v != 0).count() as u64;
        writeln!(
            out,
            "  {:<22}{} total  (avg {:.1} per report)",
            "Fix satellites",
            fmt_count(fix_count),
            fix_count as f64 / m as f64
        )
        .ok();
    }
}

fn inspect_markers(file: &SizeCheckedFile, out: &mut String) {
    use std::fmt::Write as _;

    let Ok(grp) = file.group("markers") else {
        writeln!(out, "{:<24}0 records", "Markers").ok();
        return;
    };

    let k = dataset_rows(&grp, "time");

    writeln!(out, "{:<24}{} records", "Markers", fmt_count(k)).ok();

    if k == 0 {
        return;
    }

    if let Some(icons) = grp.dataset("icon").ok().and_then(|ds| ds.read::<u8>().ok()) {
        let histogram = icon_histogram(&icons);
        if !histogram.is_empty() {
            writeln!(out, "  {:<22}{histogram}", "icons").ok();
        }
    }

    let labels: Option<Vec<FieldRow<MarkerLabelField>>> = read_field_rows(&grp, "label");
    if let Some(labels) = labels {
        let preview = quoted_values(&labels);
        if !preview.is_empty() {
            writeln!(out, "  {:<22}{}", "labels", preview_list(&preview)).ok();
        }
        write_unreadable_rows(&labels, "label", out);
    }
}

fn inspect_event_markers(file: &SizeCheckedFile, out: &mut String) {
    use std::fmt::Write as _;

    let Ok(grp) = file.group("event_markers") else {
        writeln!(out, "{:<24}0 records", "Event Markers").ok();
        return;
    };

    let n = dataset_rows(&grp, "sys_time_us");

    writeln!(out, "{:<24}{} records", "Event Markers", fmt_count(n)).ok();

    if n == 0 {
        return;
    }

    if let Some(times) = grp
        .dataset("sys_time_us")
        .ok()
        .and_then(|ds| ds.read::<u64>().ok())
        && let Some((earliest, latest)) = earliest_and_latest_time(&times)
    {
        writeln!(
            out,
            "  {:<22}{} → {}",
            "time",
            earliest.strftime(TIME_FORMAT),
            latest.strftime(TIME_FORMAT)
        )
        .ok();
    }

    let paths: Option<Vec<FieldRow<VariantPathField>>> = read_field_rows(&grp, "variant_path");
    if let Some(paths) = paths {
        let mut markers_per_path: BTreeMap<&str, u64> = BTreeMap::new();
        for path in paths.iter().filter_map(|row| row.as_ref().ok()) {
            *markers_per_path.entry(path.as_str()).or_default() += 1;
        }
        writeln!(
            out,
            "  {:<22}{} distinct",
            "variant paths",
            fmt_count(markers_per_path.len() as u64)
        )
        .ok();
        for (path, markers) in markers_per_path.iter().take(MAX_LISTED_ENTRIES) {
            writeln!(out, "    {path:<19} ×{markers}").ok();
        }
        if markers_per_path.len() > MAX_LISTED_ENTRIES {
            writeln!(out, "    …").ok();
        }
        write_unreadable_rows(&paths, "variant_path", out);
    }

    let annotations: Option<Vec<FieldRow<AnnotationField>>> = read_field_rows(&grp, "annotation");
    if let Some(annotations) = annotations {
        let preview = quoted_values(&annotations);
        if !preview.is_empty() {
            writeln!(out, "  {:<22}{}", "annotations", preview_list(&preview)).ok();
        }
        write_unreadable_rows(&annotations, "annotation", out);
    }
}

fn inspect_event_marker_styles(file: &SizeCheckedFile, out: &mut String) {
    use std::fmt::Write as _;

    let Ok(grp) = file.group("event_marker_styles") else {
        writeln!(out, "{:<24}0 records", "Event Marker Styles").ok();
        return;
    };

    let paths: Option<Vec<FieldRow<VariantPathField>>> = read_field_rows(&grp, "variant_path");
    let Some(paths) = paths else {
        writeln!(out, "{:<24}unreadable variant_path", "Event Marker Styles").ok();
        return;
    };

    writeln!(
        out,
        "{:<24}{} records",
        "Event Marker Styles",
        fmt_count(paths.len() as u64)
    )
    .ok();

    let icons: Vec<FieldRow<IconNameField>> =
        read_field_rows(&grp, "icon_name").unwrap_or_default();
    let colors: Vec<FieldRow<ColorHexField>> =
        read_field_rows(&grp, "color_hex").unwrap_or_default();

    for (record, path) in paths.iter().enumerate().take(MAX_LISTED_ENTRIES) {
        match path {
            Ok(path) => {
                let label = if path.is_empty() {
                    ABSENT_VALUE
                } else {
                    path.as_str()
                };
                writeln!(
                    out,
                    "  {:<21} {}",
                    label,
                    icon_and_color(icons.get(record), colors.get(record))
                )
                .ok();
            }
            Err(_) => {
                let label = format!("row {record}");
                writeln!(
                    out,
                    "  {label:<21} {}",
                    icon_and_color(icons.get(record), colors.get(record))
                )
                .ok();
            }
        }
    }
    if paths.len() > MAX_LISTED_ENTRIES {
        writeln!(out, "  …").ok();
    }
    write_unreadable_rows(&paths, "variant_path", out);
    write_unreadable_rows(&icons, "icon_name", out);
    write_unreadable_rows(&colors, "color_hex", out);
}

fn inspect_channels(file: &SizeCheckedFile, out: &mut String) {
    use std::fmt::Write as _;

    let Ok(root) = file.group("channels") else {
        writeln!(out, "{:<24}0 channels", "Channels").ok();
        return;
    };

    let mut names = root.groups().unwrap_or_default();
    names.sort();
    writeln!(
        out,
        "{:<24}{} channels",
        "Channels",
        fmt_count(names.len() as u64)
    )
    .ok();
    for name in &names {
        let Ok(grp) = root.group(name) else {
            continue;
        };
        let samples = dataset_rows(&grp, "value");
        let attrs = grp.decodable_attrs().ok();
        let unit = attrs
            .as_ref()
            .and_then(|a| string_attr(a, "unit"))
            .map_or_else(String::new, |u| format!(" {u}"));
        writeln!(out, "  {:<22}{} samples{unit}", name, fmt_count(samples)).ok();
        if let Some(components) = attrs
            .as_ref()
            .and_then(|a| string_array_attr(a, "components"))
        {
            writeln!(out, "    {:<20}{}", "components", components.join(", ")).ok();
        }
        if let Some(period_deg) = attrs.as_ref().and_then(|a| f64_attr(a, "period_deg")) {
            writeln!(out, "    {:<20}{period_deg:.1}°", "period").ok();
        }
        if let Some(description) = attrs.as_ref().and_then(|a| string_attr(a, "description")) {
            writeln!(out, "    {:<20}{description:?}", "description").ok();
        }
        if let Some(times) = grp
            .dataset("time")
            .ok()
            .and_then(|ds| ds.read::<i64>().ok())
            && let Some((first, last)) = first_and_last_time(&times)
        {
            writeln!(
                out,
                "    {:<20}{} → {}",
                "time",
                first.strftime(TIME_FORMAT),
                last.strftime(TIME_FORMAT)
            )
            .ok();
        }
    }
}

/// The rows the dataset declares, `0` where the group holds no such dataset or
/// its shape cannot be read.
fn dataset_rows(grp: &SizeCheckedGroup, name: &str) -> u64 {
    grp.dataset(name)
        .ok()
        .and_then(|ds| ds.shape().ok())
        .and_then(|shape| shape.first().copied())
        .unwrap_or(0)
}

/// The rows of a fixed-width string dataset, each decoded or holding the error
/// the reader returns for it. `None` where the group has no such dataset or it
/// cannot be read.
fn read_field_rows<const ROW_BYTES: usize>(
    grp: &SizeCheckedGroup,
    name: &str,
) -> Option<Vec<FieldRow<FixedWidthString<ROW_BYTES>>>> {
    let flat = grp.dataset(name).ok()?.read::<u8>().ok()?;
    Some(
        flat.chunks(ROW_BYTES)
            .map(FixedWidthString::decode_row)
            .collect(),
    )
}

/// Every value the rows decode to, quoted, skipping the rows the reader rejects
/// and those holding the empty value the format writes for an absent one.
fn quoted_values<const ROW_BYTES: usize>(
    rows: &[FieldRow<FixedWidthString<ROW_BYTES>>],
) -> Vec<String> {
    rows.iter()
        .filter_map(|row| row.as_ref().ok())
        .filter(|value| !value.is_empty())
        .map(|value| format!("{:?}", value.as_str()))
        .collect()
}

/// Lists the rows of `field` the reader rejects, at most [`PREVIEW_ROWS`] of
/// them.
fn write_unreadable_rows<const ROW_BYTES: usize>(
    rows: &[FieldRow<FixedWidthString<ROW_BYTES>>],
    field: &str,
    out: &mut String,
) {
    use std::fmt::Write as _;

    let unreadable: Vec<(usize, &FixedWidthStringError)> = rows
        .iter()
        .enumerate()
        .filter_map(|(record, row)| row.as_ref().err().map(|error| (record, error)))
        .collect();
    if unreadable.is_empty() {
        return;
    }

    let label = format!("unreadable {field}");
    writeln!(
        out,
        "  {label:<21} {} / {} rows",
        fmt_count(unreadable.len() as u64),
        fmt_count(rows.len() as u64)
    )
    .ok();
    for (record, error) in unreadable.iter().take(PREVIEW_ROWS) {
        let label = format!("row {record}");
        writeln!(out, "    {label:<19} {error}").ok();
    }
    if unreadable.len() > PREVIEW_ROWS {
        writeln!(out, "    …").ok();
    }
}

/// The icon and the color one event marker style sets, as one value. Absent
/// where the style leaves both to the app. For a row the reader rejects, the
/// value states its dataset. [`write_unreadable_rows`] lists that row's error.
fn icon_and_color(
    icon: Option<&FieldRow<IconNameField>>,
    color: Option<&FieldRow<ColorHexField>>,
) -> String {
    let mut parts: Vec<String> = Vec::new();
    match icon {
        Some(Ok(name)) => match EventMarkerIconChoice::from_wire_name(name.as_str()) {
            EventMarkerIconChoice::Auto => {}
            EventMarkerIconChoice::Icon(icon) => parts.push(icon.name().to_owned()),
            EventMarkerIconChoice::Unrecognized(name) => {
                parts.push(format!("unrecognized icon {name:?}"));
            }
        },
        Some(Err(_)) => parts.push("unreadable icon_name".to_owned()),
        None => {}
    }
    match color {
        Some(Ok(value)) => match EventMarkerColor::from_wire_value(value.as_str()) {
            EventMarkerColor::Auto => {}
            EventMarkerColor::Hex(hex) => parts.push(hex),
            EventMarkerColor::Unrecognized(value) => {
                parts.push(format!("unrecognized color {value:?}"));
            }
        },
        Some(Err(_)) => parts.push("unreadable color_hex".to_owned()),
        None => {}
    }

    if parts.is_empty() {
        ABSENT_VALUE.to_owned()
    } else {
        parts.join(", ")
    }
}

/// `items` joined with `, `, at most [`PREVIEW_ROWS`] of them, with `…` where
/// more follow.
fn preview_list(items: &[String]) -> String {
    let shown = items
        .iter()
        .take(PREVIEW_ROWS)
        .map(String::as_str)
        .collect::<Vec<&str>>()
        .join(", ");
    if items.len() > PREVIEW_ROWS {
        format!("{shown}, …")
    } else {
        shown
    }
}

fn fmt_count(n: u64) -> String {
    let s = n.to_string();
    let mut buf = String::with_capacity(s.len() + s.len() / 3);
    for (i, ch) in s.chars().rev().enumerate() {
        if i > 0 && i % 3 == 0 {
            buf.push(' ');
        }
        buf.push(ch);
    }
    buf.chars().rev().collect()
}

/// The first and the last timestamp of a microsecond dataset, in the order the
/// file holds them.
fn first_and_last_time(micros: &[i64]) -> Option<(Timestamp, Timestamp)> {
    let first = Timestamp::from_microsecond(*micros.first()?).ok()?;
    let last = Timestamp::from_microsecond(*micros.last()?).ok()?;
    Some((first, last))
}

/// The earliest and the latest timestamp of a microsecond dataset, skipping the
/// rows holding [`ABSENT_TIMESTAMP_MICROS`].
fn earliest_and_latest_time(micros: &[u64]) -> Option<(Timestamp, Timestamp)> {
    let stamped = || {
        micros
            .iter()
            .copied()
            .filter(|&value| value != ABSENT_TIMESTAMP_MICROS)
    };
    let earliest = Timestamp::from_microsecond(stamped().min()?.cast_signed()).ok()?;
    let latest = Timestamp::from_microsecond(stamped().max()?.cast_signed()).ok()?;
    Some((earliest, latest))
}

fn min_max_f64(vals: &[f64]) -> (f64, f64) {
    vals.iter()
        .filter(|v| !v.is_nan())
        .fold((f64::INFINITY, f64::NEG_INFINITY), |(mn, mx), &v| {
            (mn.min(v), mx.max(v))
        })
}

/// The lowest and the highest value a dataset holds, and how many of its rows
/// hold one at all. A row holding NaN, the `.gtd` encoding of an absent value,
/// is counted and enters neither bound.
struct MeasuredRange {
    min: f64,
    max: f64,
    present: usize,
    rows: usize,
}

impl MeasuredRange {
    fn of(values: impl IntoIterator<Item = f64>) -> Self {
        let mut range = Self {
            min: f64::INFINITY,
            max: f64::NEG_INFINITY,
            present: 0,
            rows: 0,
        };
        for value in values {
            range.rows += 1;
            if !value.is_nan() {
                range.min = range.min.min(value);
                range.max = range.max.max(value);
                range.present += 1;
            }
        }
        range
    }

    /// The range with `unit_suffix` after its high value, and how many rows
    /// hold a value. The absent marker where none do. `unit_suffix` opens with
    /// a space for a unit written with one (` dB-Hz`) and without for one
    /// written without (`°`).
    fn line_value(&self, unit_suffix: &str) -> String {
        if self.present == 0 {
            return format!(
                "{ABSENT_VALUE}  (0 / {} present)",
                fmt_count(self.rows as u64)
            );
        }
        format!(
            "{:.1} – {:.1}{unit_suffix}  ({} / {} present)",
            self.min,
            self.max,
            fmt_count(self.present as u64),
            fmt_count(self.rows as u64)
        )
    }
}

fn constellation_names(codes: &[u8]) -> Vec<&'static str> {
    use strum::EnumCount;
    let mut seen = [false; Constellation::COUNT];
    for &c in codes {
        if let Some(slot) = seen.get_mut(c as usize) {
            *slot = true;
        }
    }
    Constellation::iter()
        .filter(|c| seen.get(c.wire_code() as usize) == Some(&true))
        .map(Constellation::display_name)
        .collect()
}

/// Every `markers/icon` code the dataset holds, with how many markers carry it,
/// in code order. A code outside the [`MarkerIcon`](crate::MarkerIcon) set is
/// listed as itself.
fn icon_histogram(codes: &[u8]) -> String {
    let mut markers_per_code: BTreeMap<u8, u64> = BTreeMap::new();
    for &code in codes {
        *markers_per_code.entry(code).or_default() += 1;
    }
    markers_per_code
        .iter()
        .map(
            |(&code, markers)| match AnnotationIcon::from_wire_code(code) {
                AnnotationIcon::Icon(icon) => format!("{} ×{markers}", icon.name()),
                AnnotationIcon::Unrecognized(code) => {
                    format!("unrecognized code {code} ×{markers}")
                }
            },
        )
        .collect::<Vec<String>>()
        .join(", ")
}

const STYLE_VARIANT_PATH_ROW_BYTES: usize = VariantPathField::CONTENT_CAPACITY + 1;

/// The most rows of a fixed-width string field the summary previews on one
/// line, and the most unreadable rows it lists.
const PREVIEW_ROWS: usize = 3;

/// The most entries a section lists one per line, with `…` where more follow.
pub(crate) const MAX_LISTED_ENTRIES: usize = 20;

const ABSENT_VALUE: &str = "—";

const TIME_FORMAT: &str = "%Y-%m-%dT%H:%M:%SZ";

const BOOT_TIME_DATATYPE: Datatype = Datatype::FixedPoint(FixedPointType::u64());

const NAVIGATION_TAG_DATATYPE: Datatype = Datatype::FixedPoint(FixedPointType::u8());
const NAVIGATION_COUNT_DATATYPE: Datatype = Datatype::FixedPoint(FixedPointType::u32());
const NAVIGATION_DOP_DATATYPE: Datatype = Datatype::FloatingPoint(
    FloatingPointType::ieee754_binary64(DatatypeByteOrder::LittleEndian),
);
