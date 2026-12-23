use gt_ui_types::MapEligibility;

#[test]
fn map_eligibility_has_no_default_escape_hatch() {
    // If `MapEligibility` implements `Default`, both implementations apply and
    // the marker type becomes ambiguous, turning this into a compile error.
    trait AmbiguousIfDefault<Marker> {
        fn marker() {}
    }
    impl<T: ?Sized> AmbiguousIfDefault<()> for T {}
    impl<T: Default> AmbiguousIfDefault<u8> for T {}

    let _ = <MapEligibility<'static> as AmbiguousIfDefault<_>>::marker;
}
