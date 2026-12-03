use crate::state::*;
use navbridge_common::NavigationKey;

#[test]
fn reconnect_requires_a_fresh_snapshot_before_showing_projection() {
    let mut state = UiState {
        core_connected: true,
        ..Default::default()
    };
    state.snapshot.projection.streaming = true;
    state.video_sequence.set(Some(42));
    state.held_navigation = Some(NavigationKey::Up);
    assert!(state.show_projection());
    state.disconnect_projection();
    assert!(!state.show_projection());
    assert!(state.held_navigation.is_none());
    assert_eq!(state.video_sequence.get(), None);
    state.core_connected = true;
    assert!(!state.show_projection());
    state.snapshot.projection.streaming = true;
    assert!(state.show_projection());
}

#[test]
fn reverse_has_priority_even_when_the_phone_connects_or_disconnects_in_reverse() {
    use navbridge_common::ReverseView;
    let mut state = UiState {
        core_connected: true,
        ..Default::default()
    };
    assert!(!state.show_projection());
    for view in [ReverseView::Camera, ReverseView::Pdc] {
        state.snapshot.vehicle.reverse = Some(true);
        state.snapshot.reverse_view = view;
        for streaming in [false, true, false, true] {
            state.snapshot.projection.streaming = streaming;
            assert!(state.reversing());
            assert!(!state.show_projection());
        }
        state.snapshot.vehicle.reverse = Some(false);
        assert!(state.show_projection());
        state.snapshot.vehicle.reverse = Some(true);
        state.snapshot.reverse_view = ReverseView::None;
        assert!(state.show_projection());
    }
}
