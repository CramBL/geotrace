use egui_kittest::kittest::{By, Queryable as _};
use gt_flare::reference::SOLAR_FLARES;
use gt_ionex::reference::IONOSPHERIC_TEC;
use gt_jam::reference::AIRCRAFT_INTERFERENCE;
use gt_solar::reference::GEOMAGNETIC_ACTIVITY;
use gt_test_utils::window_fit::{CRAMPED_VIEWPORT, NARROW_VIEWPORT, SHORT_VIEWPORT};
use gt_test_utils::{
    AuditedWindow, HarnessInteraction as _, TestHarness, WindowFitAssertions as _,
};
use gt_ui_types::reference::{
    Abbreviation, ColumnWidth, ReferenceBlock, ReferenceDocument, ReferenceTable, Source,
    TableCell, TableColumn,
};
use rstest::rstest;

use super::{CITATION_SEPARATOR, ReferenceWindow, WRAPPING_COLUMN_WIDTH};

fn harness_showing<'a>(
    document: ReferenceDocument,
    dark_mode: bool,
) -> TestHarness<'a, ReferenceWindow> {
    harness_showing_at(document, dark_mode, HARNESS_SIZE)
}

fn harness_showing_at<'a>(
    document: ReferenceDocument,
    dark_mode: bool,
    viewport: egui::Vec2,
) -> TestHarness<'a, ReferenceWindow> {
    let mut window = ReferenceWindow::new();
    window.open(document);
    let mut harness = TestHarness::builder()
        .size(viewport)
        .theme(dark_mode)
        .ui_state(
            |ui: &mut egui::Ui, window: &mut ReferenceWindow| window.show(ui.ctx()),
            window,
        );
    harness.run();
    harness
}

/// Scrolls the window's content to its end, where the sources footer sits.
fn scroll_to_end(harness: &mut TestHarness<'_, ReferenceWindow>, document: ReferenceDocument) {
    let Some(window_rect) = harness.inner.window_rect(document.title) else {
        panic!("the reference window is open");
    };
    harness.inner.scroll_wheel_at(
        window_rect.center(),
        -SCROLL_TO_END_POINTS,
        SCROLL_SETTLE_FRAMES,
    );
}

/// Scrolls until the widget labelled `label` sits in the upper half of the
/// window, so a snapshot of one block does not depend on how much prose runs
/// above it.
fn scroll_to_block(
    harness: &mut TestHarness<'_, ReferenceWindow>,
    document: ReferenceDocument,
    label: &str,
) {
    let Some(window_rect) = harness.inner.window_rect(document.title) else {
        panic!("the reference window is open");
    };
    for _ in 0..SCROLL_STEP_LIMIT {
        let Some(node) = harness.inner.query_by_label_contains(label) else {
            panic!("{label:?} is not in the document");
        };
        if node.rect().top() <= window_rect.center().y {
            return;
        }
        harness.inner.scroll_wheel_at(
            window_rect.center(),
            -SCROLL_STEP_POINTS,
            SCROLL_SETTLE_FRAMES,
        );
    }
    panic!("{label:?} never came into view");
}

/// The URLs of the [`egui::OutputCommand::OpenUrl`] commands in the output of
/// the frame just run.
fn opened_urls(harness: &TestHarness<'_, ReferenceWindow>) -> Vec<String> {
    harness
        .inner
        .output()
        .platform_output
        .commands
        .iter()
        .filter_map(|command| match command {
            egui::OutputCommand::OpenUrl(open_url) => Some(open_url.url.clone()),
            egui::OutputCommand::CopyText(_)
            | egui::OutputCommand::CopyImage(_)
            | egui::OutputCommand::TextSelectionSettled(_) => None,
        })
        .collect()
}

#[derive(Debug, Clone, Copy)]
enum DocumentPosition {
    End,
    Top,
}

/// Each document in both themes at both of its ends. A top holds the
/// document's illustrations and its display equations, tinted to the theme's
/// text colour. An end holds the tables, the query examples in the editor's
/// syntax colors, and the sources footer.
#[rstest]
#[case(
    GEOMAGNETIC_ACTIVITY,
    true,
    DocumentPosition::Top,
    "reference_window_geomagnetic"
)]
#[case(
    GEOMAGNETIC_ACTIVITY,
    false,
    DocumentPosition::Top,
    "reference_window_geomagnetic_light"
)]
#[case(
    GEOMAGNETIC_ACTIVITY,
    true,
    DocumentPosition::End,
    "reference_window_geomagnetic_end"
)]
#[case(
    GEOMAGNETIC_ACTIVITY,
    false,
    DocumentPosition::End,
    "reference_window_geomagnetic_end_light"
)]
#[case(IONOSPHERIC_TEC, true, DocumentPosition::Top, "reference_window_tec")]
#[case(
    IONOSPHERIC_TEC,
    false,
    DocumentPosition::Top,
    "reference_window_tec_light"
)]
#[case(
    IONOSPHERIC_TEC,
    true,
    DocumentPosition::End,
    "reference_window_tec_end"
)]
#[case(
    IONOSPHERIC_TEC,
    false,
    DocumentPosition::End,
    "reference_window_tec_end_light"
)]
#[case(SOLAR_FLARES, true, DocumentPosition::Top, "reference_window_flares")]
#[case(
    SOLAR_FLARES,
    false,
    DocumentPosition::Top,
    "reference_window_flares_light"
)]
#[case(
    SOLAR_FLARES,
    true,
    DocumentPosition::End,
    "reference_window_flares_end"
)]
#[case(
    SOLAR_FLARES,
    false,
    DocumentPosition::End,
    "reference_window_flares_end_light"
)]
#[case(
    AIRCRAFT_INTERFERENCE,
    true,
    DocumentPosition::Top,
    "reference_window_interference"
)]
#[case(
    AIRCRAFT_INTERFERENCE,
    false,
    DocumentPosition::Top,
    "reference_window_interference_light"
)]
#[case(
    AIRCRAFT_INTERFERENCE,
    true,
    DocumentPosition::End,
    "reference_window_interference_end"
)]
#[case(
    AIRCRAFT_INTERFERENCE,
    false,
    DocumentPosition::End,
    "reference_window_interference_end_light"
)]
fn snapshot_the_reference_window(
    #[case] document: ReferenceDocument,
    #[case] dark_mode: bool,
    #[case] position: DocumentPosition,
    #[case] snapshot_name: &str,
) {
    let mut harness = harness_showing(document, dark_mode);
    if matches!(position, DocumentPosition::End) {
        scroll_to_end(&mut harness, document);
    }
    harness.snapshot_with_color_tolerance(snapshot_name);
}

/// The plot illustration of the TEC document, at the width the window gives
/// it: the storm's own [TEC] line over the quiet-time median behind it.
#[test]
fn snapshot_reference_window_tec_storm_plot() {
    let mut harness = harness_showing(IONOSPHERIC_TEC, true);

    scroll_to_block(&mut harness, IONOSPHERIC_TEC, STORM_PLOT_FRAME_LABEL);

    harness.snapshot_with_color_tolerance("reference_window_tec_storm_plot");
}

/// A reader who cannot see the equation image is offered the equation as one
/// line of text.
#[test]
fn an_equation_carries_its_line_of_text() {
    let harness = harness_showing(IONOSPHERIC_TEC, true);
    assert!(
        harness
            .inner
            .query_by_label_contains("STEC = integral of N_e along the signal path")
            .is_some(),
        "the equation's alt text reaches the accessibility tree"
    );
}

#[test]
fn hovering_an_abbreviation_shows_its_full_form_under_the_help_cursor() {
    let mut harness = harness_showing(GEOMAGNETIC_ACTIVITY, true);
    let first_abbreviation = harness
        .inner
        .topmost_matching(By::new().label("GNSS"))
        .rect()
        .center();
    harness.inner.hover_at_and_settle(first_abbreviation, 3);
    harness
        .inner
        .run_steps(gt_test_utils::TOOLTIP_LAYOUT_FRAMES);
    assert!(
        harness
            .inner
            .query_by_label_contains("Global Navigation Satellite System")
            .is_some(),
        "the hover shows the full form"
    );
    assert_eq!(
        harness.inner.output().platform_output.cursor_icon,
        egui::CursorIcon::Help
    );
}

#[test]
fn the_sources_footer_links_every_source() {
    let mut harness = harness_showing(GEOMAGNETIC_ACTIVITY, true);
    scroll_to_end(&mut harness, GEOMAGNETIC_ACTIVITY);
    for source in GEOMAGNETIC_ACTIVITY.sources {
        assert!(
            harness
                .inner
                .query_all(By::new().label(source.name))
                .next()
                .is_some(),
            "the footer links {:?}",
            source.name
        );
    }
}

#[test]
fn hovering_a_source_shows_its_url() {
    let mut harness = harness_showing(GEOMAGNETIC_ACTIVITY, true);
    scroll_to_end(&mut harness, GEOMAGNETIC_ACTIVITY);
    let Some(source) = GEOMAGNETIC_ACTIVITY.sources.first() else {
        panic!("the document lists sources");
    };
    harness
        .inner
        .hover_and_settle(By::new().label(source.name), 3);
    harness
        .inner
        .run_steps(gt_test_utils::TOOLTIP_LAYOUT_FRAMES);
    assert!(
        harness.inner.query_by_label_contains(source.url).is_some(),
        "the hover shows {:?}",
        source.url
    );
}

/// A clicked hyperlink adds an [`egui::OutputCommand::OpenUrl`] to the
/// platform output, and eframe's `links` feature opens that URL in the system
/// browser.
#[test]
fn clicking_a_source_opens_its_url() {
    let mut harness = harness_showing(GEOMAGNETIC_ACTIVITY, true);
    scroll_to_end(&mut harness, GEOMAGNETIC_ACTIVITY);
    let Some(source) = GEOMAGNETIC_ACTIVITY.sources.first() else {
        panic!("the document lists sources");
    };
    harness.inner.get_by_label(source.name).click();
    harness.step();
    assert_eq!(opened_urls(&harness), vec![source.url]);
}

#[test]
fn closing_the_window_drops_the_document() {
    let mut harness = harness_showing(GEOMAGNETIC_ACTIVITY, true);
    harness.inner.get_by_label("Close window").click();
    harness.run();
    assert!(!harness.state().is_open());
}

/// The committed illustrations and equations decode with the codecs the app
/// builds in.
#[rstest]
#[case(GEOMAGNETIC_ACTIVITY)]
#[case(IONOSPHERIC_TEC)]
#[case(SOLAR_FLARES)]
#[case(AIRCRAFT_INTERFERENCE)]
fn every_image_decodes(#[case] document: ReferenceDocument) {
    for asset in document.images() {
        assert!(
            super::decode_image(asset).is_some(),
            "{} decodes",
            asset.asset_name
        );
    }
}

/// Every equation asset is committed as black glyphs whose coverage is in the
/// alpha channel, which is what the window's tint multiplies against. An asset
/// rendered in any other colour would paint the equation in that colour times
/// the theme's text colour.
#[rstest]
#[case(GEOMAGNETIC_ACTIVITY)]
#[case(IONOSPHERIC_TEC)]
#[case(SOLAR_FLARES)]
#[case(AIRCRAFT_INTERFERENCE)]
fn every_equation_asset_is_black_with_its_coverage_in_alpha(#[case] document: ReferenceDocument) {
    for block in document.blocks {
        let ReferenceBlock::Equation(equation) = block else {
            continue;
        };
        let decoded = super::decode_image(equation.image).expect("the asset decodes");
        assert!(
            decoded
                .pixels()
                .iter()
                .all(|pixel| pixel.r() == 0 && pixel.g() == 0 && pixel.b() == 0),
            "{} holds a pixel that is not black",
            equation.image.asset_name
        );
        let peak_coverage = decoded
            .pixels()
            .iter()
            .map(egui::Color32::a)
            .max()
            .unwrap_or_default();
        assert!(
            peak_coverage > MIN_EQUATION_PEAK_COVERAGE,
            "{} peaks at {peak_coverage} coverage, too faint to tint",
            equation.image.asset_name
        );
    }
}

/// The queries the material offers run as written, so a change to the query
/// language cannot leave the reference material handing out a broken example.
#[rstest]
#[case(GEOMAGNETIC_ACTIVITY)]
#[case(IONOSPHERIC_TEC)]
#[case(SOLAR_FLARES)]
#[case(AIRCRAFT_INTERFERENCE)]
fn every_query_example_checks_clean(#[case] document: ReferenceDocument) {
    for text in document.query_examples() {
        let query = gt_query::parse(text)
            .unwrap_or_else(|diagnostic| panic!("{text:?} parses: {diagnostic:?}"));
        gt_query::check(&query, &gt_query::ChannelSchema::new())
            .unwrap_or_else(|diagnostic| panic!("{text:?} checks: {diagnostic:?}"));
    }
}

/// The window snapshots show the comma raised with the numbers.
#[test]
fn adjacent_citations_are_separated_by_a_comma() {
    let harness = harness_showing(ADJACENT_CITATION_DOCUMENT, true);
    let first = harness.inner.get_by_label("1").rect();
    let separator = harness.inner.get_by_label(CITATION_SEPARATOR).rect();
    let second = harness.inner.get_by_label("2").rect();

    assert!(
        first.left() < separator.left() && separator.left() < second.left(),
        "the comma at {separator:?} sits between {first:?} and {second:?}"
    );
}

/// Prose in a column with a width of its own wraps inside that width.
#[test]
fn a_long_cell_wraps_within_its_column() {
    let harness = harness_showing(WRAPPING_TABLE_DOCUMENT, true);
    let cell = harness
        .inner
        .get_by_label_contains("A cell whose sentence")
        .rect();
    let last_span = harness.inner.get_by_label("GNSS").rect();

    assert!(
        cell.width() <= WRAPPING_COLUMN_WIDTH,
        "the cell laid out in {} points, wider than the column",
        cell.width()
    );
    assert!(
        last_span.top() > cell.top(),
        "the cell ends on the line it starts on"
    );
}

/// Every reference document stays inside the screen at any viewport: its
/// prose, tables and illustrations scroll inside it.
#[rstest]
fn the_reference_window_fits_every_viewport(
    #[values(
        AIRCRAFT_INTERFERENCE,
        GEOMAGNETIC_ACTIVITY,
        IONOSPHERIC_TEC,
        SOLAR_FLARES
    )]
    document: ReferenceDocument,
    #[values(CRAMPED_VIEWPORT, NARROW_VIEWPORT, SHORT_VIEWPORT)] viewport: egui::Vec2,
) {
    let mut harness = harness_showing_at(document, true, viewport);
    harness.inner.run_steps(8);

    harness
        .inner
        .assert_window_fits_the_viewport(AuditedWindow::titled(document.title));
}

/// Room for the window at its default size.
const HARNESS_SIZE: egui::Vec2 = egui::vec2(1120.0, 820.0);

/// Far enough to reach the end of any document the window holds.
const SCROLL_TO_END_POINTS: f32 = 6000.0;

/// Frames the scroll's smooth animation takes to come to rest.
const SCROLL_SETTLE_FRAMES: usize = 12;

/// Coverage an equation asset's darkest pixel reaches, below which its glyphs
/// would tint to a wash of the text colour.
const MIN_EQUATION_PEAK_COVERAGE: u8 = 200;

/// One wheel step of the search, small enough that a block cannot be
/// scrolled past in a single step.
const SCROLL_STEP_POINTS: f32 = 300.0;

/// Steps the search takes before giving up, which covers any document the
/// window holds.
const SCROLL_STEP_LIMIT: usize = 20;

/// The frame label of the TEC document's plot illustration, which the scroll
/// searches for.
const STORM_PLOT_FRAME_LABEL: &str = "grid node 40 N";

/// Prose citing two sources at once, written without a comma of its own so the
/// only comma the window renders is the one it writes between the citations.
const ADJACENT_CITATION_DOCUMENT: ReferenceDocument = ReferenceDocument {
    title: "Adjacent citations",
    link_question: "How do adjacent citations affect GNSS?",
    blocks: &[ReferenceBlock::Paragraph(
        "Two sources say so.[^first][^second]",
    )],
    abbreviations: &[],
    sources: &[
        Source {
            citation_key: "first",
            name: "First source",
            url: "https://example.invalid/first",
        },
        Source {
            citation_key: "second",
            name: "Second source",
            url: "https://example.invalid/second",
        },
    ],
};

/// A cell long enough to need a second line in the column it belongs to.
const WRAPPING_CELL_PROSE: &str = "A cell whose sentence runs past the width of the column it \
                                   belongs to, ending on [GNSS].";

const WRAPPING_TABLE_DOCUMENT: ReferenceDocument = ReferenceDocument {
    title: "Wrapping table",
    link_question: "How does a wrapping table affect GNSS?",
    blocks: &[ReferenceBlock::Table(ReferenceTable {
        title: "One wrapping column",
        columns: &[TableColumn {
            header: "Effects",
            width: ColumnWidth::Wraps,
        }],
        rows: &[&[TableCell::Prose(WRAPPING_CELL_PROSE)]],
    })],
    abbreviations: &[Abbreviation {
        short_form: "GNSS",
        full_form: "Global Navigation Satellite System",
    }],
    sources: &[],
};
