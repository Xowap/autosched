//! The prerequisites of the end-to-end suite (`docs/spec/10-e2e.md`).
//!
//! A missing prerequisite is a **failure with a clear message**, never a silent
//! skip: a scenario that quietly proves nothing is worse than no scenario at
//! all. `scripts/e2e.sh` runs this first, so a broken machine fails in seconds
//! instead of after a full scenario.

use autosched_e2e::prereq;

#[test]
fn the_machine_can_run_the_end_to_end_suite() {
    // The private display, its D-Bus session, the AT-SPI bus and the
    // accessibility client every scenario uses.
    prereq::require(&prereq::display_and_accessibility()).expect("the display and accessibility");
    // The real binary, built by scripts/e2e.sh before this suite runs.
    prereq::built_binary().expect("the autosched binary");
    // The session mechanism itself, and the runtime directory it must never
    // take from the user.
    assert!(
        prereq::session_script().is_file(),
        "{} is missing",
        prereq::session_script().display()
    );
    assert!(
        !prereq::artifacts_root().starts_with("/run/user"),
        "the artifacts must not live in the user's runtime directory"
    );
}

#[test]
fn the_s3_scenario_has_its_container() {
    prereq::require(&prereq::docker()).expect("docker and the SeaweedFS image");
}
