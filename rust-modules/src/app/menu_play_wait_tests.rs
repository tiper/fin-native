use super::*;
use plx_plex::plex::ServerId;

fn wait() -> MenuPlayAwait {
    MenuPlayAwait::for_external_launch(ServerId::from_raw(1), "11571".into(), false, Some(446_000_000_000), None, true, 0)
}

#[test]
fn a_wait_that_replaces_the_player_outlasts_it_until_its_ceiling() {
    assert!(wait().outlasting_player().waits_behind_player(false), "the old player is still leaving");
    assert!(!wait().outlasting_player().waits_behind_player(true), "past the ceiling it gives up");
    assert!(!wait().waits_behind_player(false), "any other wait yields to a player that is up");
}
