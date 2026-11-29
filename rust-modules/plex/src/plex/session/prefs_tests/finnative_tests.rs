//! FinNative's own preference row, `audio_conversion` (where audio this television cannot decode is
//! converted), checked here so `prefs_tests.rs` keeps PlxNative's text. The two generic tables that must
//! name every row stay in the parent: the descriptor count and `garbage_fixtures`.

use super::*;
use super::super::prefs::AudioConversionPref;
use super::super::AudioConversion;

/// The marker names its own field: writing the row writes `audio_conversion` and nothing else.
#[test]
fn the_audio_conversion_row_names_its_own_field() {
    check_row::<AudioConversionPref>(AudioConversion::Tv);
}

/// The facts the row declares, pinned like the Profile rows of `the_declared_live_and_settings_facts_are_the_ones_main_has`:
/// a live setting with a Confirm Settings row, per profile with the TV's value as fallback.
#[test]
fn the_audio_conversion_row_declares_the_facts_of_a_profile_setting() {
    let d = DESCRIPTORS.iter().find(|d| d.key == "audio_conversion").expect("the row is in the table");
    assert_eq!(d.settings, Some(SettingsWrite::Confirm));
    assert!(d.live, "audio_conversion has a cell in media");
    assert_eq!(d.scope, Scope::Profile);
    assert_eq!(d.fallback, Fallback::LegacyInstallKey);
    assert!(!d.account_bound);
}
