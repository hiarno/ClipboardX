use super::*;
use crate::ffi::cocoa_display::CocoaScreenMetrics;

fn make_heterogeneous_space() -> CocoaMultiDisplaySpace {
    let primary_h = 900.0;
    let primary = CocoaScreenMetrics::from_cocoa_frames(
        primary_h,
        (0.0, 0.0, 1440.0, 900.0),
        (0.0, 55.0, 1440.0, 820.0),
        2.0,
    );
    let external = CocoaScreenMetrics::from_cocoa_frames(
        primary_h,
        (1440.0, 0.0, 1920.0, 1080.0),
        (1440.0, 0.0, 1920.0, 1055.0),
        1.0,
    );
    CocoaMultiDisplaySpace::new(&[primary, external])
}

#[test]
fn build_display_capture_targets_maps_retina_2x_and_external_1x_accurately() {
    let space = make_heterogeneous_space();
    let cg_displays = vec![
        RawCgDisplayBounds {
            display_id: 101,
            x: 0.0,
            y: 0.0,
            width: 1440.0,
            height: 900.0,
        },
        RawCgDisplayBounds {
            display_id: 202,
            x: 1440.0,
            y: -180.0,
            width: 1920.0,
            height: 1080.0,
        },
        RawCgDisplayBounds {
            display_id: 303,
            x: 0.0,
            y: 0.0,
            width: 0.0,
            height: 900.0,
        },
        RawCgDisplayBounds {
            display_id: 404,
            x: f64::NAN,
            y: 0.0,
            width: 1920.0,
            height: 1080.0,
        },
    ];

    let targets = build_display_capture_targets(&space, &cg_displays);
    assert_eq!(targets.len(), 2);

    assert_eq!(targets[0].display_id, 101);
    assert_eq!(targets[0].bounds_phys, (0, 0, 2880, 1800));
    assert_eq!(targets[0].logical_width, 1440.0);
    assert_eq!(targets[0].logical_height, 900.0);
    assert_eq!(targets[0].scale_factor, 2.0);
    assert_eq!((targets[0].width_px, targets[0].height_px), (2880, 1800));

    assert_eq!(targets[1].display_id, 202);
    assert_eq!(targets[1].bounds_phys, (2880, -360, 4800, 720));
    assert_eq!(targets[1].logical_width, 1920.0);
    assert_eq!(targets[1].logical_height, 1080.0);
    assert_eq!(targets[1].scale_factor, 1.0);
    assert_eq!((targets[1].width_px, targets[1].height_px), (1920, 1080));
}

#[test]
fn filter_and_map_cg_windows_drops_non_zero_layer_tiny_and_own_pid_and_preserves_z_order() {
    let space = make_heterogeneous_space();
    let own_pid = 4242;
    let raw = vec![
        // Menu bar / status item (layer != 0) -> dropped
        RawCgWindowInfo {
            window_id: 1,
            owner_pid: 100,
            layer: 25,
            bounds_pts: (0.0, 0.0, 1440.0, 25.0),
            owner_app: Some("Window Server".to_owned()),
        },
        // Own ClipboardX window -> dropped when exclude_own_windows = true
        RawCgWindowInfo {
            window_id: 2,
            owner_pid: own_pid,
            layer: 0,
            bounds_pts: (100.0, 100.0, 420.0, 560.0),
            owner_app: Some("ClipboardX".to_owned()),
        },
        // Tiny helper window (< 16pt) -> dropped
        RawCgWindowInfo {
            window_id: 3,
            owner_pid: 200,
            layer: 0,
            bounds_pts: (50.0, 50.0, 15.5, 200.0),
            owner_app: Some("Helper".to_owned()),
        },
        // Topmost valid external window on 2x Retina display
        RawCgWindowInfo {
            window_id: 10,
            owner_pid: 300,
            layer: 0,
            bounds_pts: (100.0, 50.0, 800.0, 600.0),
            owner_app: Some("Safari".to_owned()),
        },
        // Exact 16pt boundary window on 1x external display -> kept
        RawCgWindowInfo {
            window_id: 11,
            owner_pid: 301,
            layer: 0,
            bounds_pts: (1540.0, 100.0, 16.0, 16.0),
            owner_app: Some("Notes".to_owned()),
        },
    ];

    let excluded = filter_and_map_cg_windows(&raw, &space, own_pid, true, &[]);
    assert_eq!(excluded.len(), 2);
    assert_eq!(excluded[0].window_id, 10);
    assert_eq!(excluded[0].z_order, 0);
    assert_eq!(excluded[0].bounds, (200, 100, 1800, 1300));
    assert_eq!(excluded[0].owner_app.as_deref(), Some("Safari"));

    assert_eq!(excluded[1].window_id, 11);
    assert_eq!(excluded[1].z_order, 1);
    assert_eq!(excluded[1].bounds, (2980, -80, 2996, -64));
    assert_eq!(excluded[1].owner_app.as_deref(), Some("Notes"));

    // Included floating own-PID pin sticker (layer 3) is preserved with 10pt shadow inset.
    let mut with_sticker = raw.clone();
    with_sticker.insert(
        0,
        RawCgWindowInfo {
            window_id: 99,
            owner_pid: own_pid,
            layer: 3,
            bounds_pts: (100.0, 50.0, 120.0, 120.0),
            owner_app: Some("ClipboardX".to_owned()),
        },
    );
    let kept = filter_and_map_cg_windows(&with_sticker, &space, own_pid, true, &[99]);
    assert_eq!(kept.len(), 3);
    assert_eq!(kept[0].window_id, 99);
    assert_eq!(kept[0].bounds, (220, 120, 420, 320));
    assert!(should_reuse_sck_cache(&[1], &[1], &[99], &[99], true, true));
    assert!(!should_reuse_sck_cache(
        &[1],
        &[1],
        &[99],
        &[99],
        true,
        false
    ));
    assert!(should_reuse_sck_cache(
        &[1],
        &[1],
        &[99],
        &[99],
        false,
        false
    ));
    assert!(!should_reuse_sck_cache(
        &[1],
        &[1],
        &[99],
        &[99, 100],
        true,
        true
    ));

    // When exclude_own_windows = false, own PID window is preserved at z_order 0.
    let included = filter_and_map_cg_windows(&raw, &space, own_pid, false, &[]);
    assert_eq!(included.len(), 3);
    assert_eq!(included[0].window_id, 2);
    assert_eq!(included[0].z_order, 0);
    assert_eq!(included[1].window_id, 10);
    assert_eq!(included[1].z_order, 1);
    assert_eq!(included[2].window_id, 11);
    assert_eq!(included[2].z_order, 2);
}

#[test]
fn select_capture_strategy_prefers_screen_capture_kit_when_available() {
    assert_eq!(
        select_capture_strategy(true),
        ScreenCaptureStrategy::ScreenCaptureKit
    );
    assert_eq!(
        select_capture_strategy(false),
        ScreenCaptureStrategy::CoreGraphicsFallback
    );
}

#[test]
fn screen_capture_prefs_url_targets_privacy_screen_capture_pane() {
    assert_eq!(
        MACOS_SCREEN_CAPTURE_PREFS_URL,
        "x-apple.systempreferences:com.apple.preference.security?Privacy_ScreenCapture"
    );
}
