//! Feed the launcher's real argv and pipe contents through the native parser.
//! No saved password or network endpoint on the host is used.
use super::{Config, config::Session};
use crate::{
    App, Startup,
    launcher_tests::launcher_at,
    profiles::{self, FixedWindowSize, ModifierLayout, Profile, VideoCodec, VirtualResolution},
};
use std::fs;

const SECRET: &str = "synthetic 互 \"login\" only";

fn open(app: &App, virtual_display: bool) -> Config {
    let launch = app.studio_command(virtual_display).unwrap();
    let mut args = launch
        .command
        .get_args()
        .map(|v| v.to_str().unwrap().to_string());
    assert_eq!(args.next().as_deref(), Some("--studio"));
    let args = args
        .chain(["--host".to_owned(), launch.host])
        .collect::<Vec<_>>();
    assert!(!args.iter().any(|v| v.contains(SECRET)));
    let pipe = launch
        .credentials
        .as_ref()
        .map_or(&[][..], |v| v.as_slice());
    Config::parse(args.into_iter(), pipe).unwrap()
}

#[test]
fn direct_profiles_cross_both_sides_of_the_launch_contract() {
    use VirtualResolution::*;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("profiles.json");
    let dimensions = FixedWindowSize {
        width: 3441,
        height: 1441,
    };
    let profile = Profile {
        id: "contract".into(),
        host: "fixture.invalid".into(),
        username: "fixture".into(),
        fallback: "[::1]:5907".into(),
        fixed_window: dimensions,
        keep_awake: true,
        reverse_scroll: true,
        windows_ime: true,
        reconnect: false,
        allow_standard_fallback: false,
        mute_on_connect: true,
        quality: Some(ard_core::FrameQuality::ReducedColor),
        ..Profile::default()
    };
    profiles::store(&path, std::slice::from_ref(&profile)).unwrap();
    let before = fs::read(&path).unwrap();
    let (mut app, _) = launcher_at(path.clone(), Startup::default());
    assert!(!open(&app, true).autostart);
    app.password.push_str(SECRET);
    for density in [Auto, Logical, Physical, Retina, Fixed4k, FixedWindow] {
        app.profile.virtual_resolution = density;
        for codec in [VideoCodec::Auto, VideoCodec::Hevc, VideoCodec::H264] {
            app.profile.video_codec = codec;
            for (i, layout) in ModifierLayout::MAPPINGS.into_iter().enumerate() {
                app.profile.key_layout = layout;
                app.profile.read_only = i > 3;
                app.profile.clipboard_to_mac = i & 1 != 0;
                app.profile.clipboard_to_windows = i & 2 != 0;
                let mut child = open(&app, true);
                assert!(child.autostart && child.hp());
                assert_eq!(child.awake_user.as_deref(), Some("fixture"));
                let plan = child.plan().unwrap();
                let actual = plan.profile;
                assert!(plan.password.as_str() == SECRET);
                assert_eq!(actual.host, profile.host);
                assert_eq!(actual.username, profile.username);
                assert_eq!(actual.fallback, profile.fallback);
                assert_eq!(actual.virtual_resolution, density);
                if density == FixedWindow {
                    assert_eq!(actual.fixed_window, dimensions);
                }
                assert_eq!(actual.video_codec, codec);
                assert_eq!(actual.allow_standard_fallback, cfg!(feature = "legacy"));
                assert_eq!(actual.mute_on_connect, !cfg!(feature = "legacy"));
                assert_eq!(actual.key_layout, layout);
                assert_eq!(actual.read_only, app.profile.read_only);
                assert_eq!(actual.clipboard, !actual.read_only);
                assert_eq!(actual.clipboard_to_mac, app.profile.clipboard_to_mac);
                assert_eq!(
                    actual.clipboard_to_windows,
                    app.profile.clipboard_to_windows
                );
                assert!(actual.keep_awake && actual.reverse_scroll);
                assert_eq!(actual.windows_ime, !cfg!(feature = "legacy"));
                assert_eq!(actual.quality, Some(ard_core::FrameQuality::ReducedColor));
                assert!(actual.virtual_display && !actual.reconnect && !actual.remember);
            }
        }
    }
    assert_eq!(fs::read(path).unwrap(), before);
}

#[test]
fn old_saved_profile_shared_and_tunneled_choices_do_not_cross_over() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("profiles.json");
    let old = br#"[{"id":"older","host":"[::1]","username":"fixture","fallback":"backup.invalid",
        "fixed_4k":true,"mac_shortcuts":false,"keep_awake":true,"video_codec":"hevc"}]"#;
    fs::write(&path, old).unwrap();
    let (mut app, _) = launcher_at(
        path.clone(),
        Startup {
            native_gpu: Some(false),
            ..Startup::default()
        },
    );
    app.password.push_str(SECRET);
    let direct = open(&app, true);
    assert!(direct.hp() && !direct.direct_gpu);
    assert!(direct.profile.allow_standard_fallback);
    assert!(!direct.profile.mute_on_connect);
    assert_eq!(direct.profile.video_codec, VideoCodec::Hevc);
    assert_eq!(
        direct.profile.virtual_resolution,
        VirtualResolution::Fixed4k
    );
    assert_eq!(direct.profile.key_layout.as_str(), "cmo");
    assert_eq!(direct.profile.fallback, "backup.invalid:5900");
    #[cfg(not(feature = "legacy"))]
    assert!(!app.studio_command(true).unwrap().local_video);

    app.profile.mute_on_connect = true;
    let mut shared = open(&app, false);
    assert_eq!(shared.session, Session::Share);
    assert_eq!(
        shared.profile.virtual_resolution,
        VirtualResolution::Physical
    );
    assert!(!shared.plan().unwrap().profile.virtual_display);
    assert!(!shared.profile.keep_awake && !shared.profile.mute_on_connect);
    app.profile.ssh = true;
    app.profile.ssh_user = "relay".into();
    app.profile.ssh_port = "2222".into();
    app.profile.ssh_identity = r"C:\Fixture only\key".into();
    let mut tunnel = open(&app, true);
    assert_eq!(tunnel.session, Session::Virtual);
    assert_eq!(tunnel.profile.video_codec, VideoCodec::Auto);
    assert_eq!(tunnel.profile.ssh_identity, app.profile.ssh_identity);
    assert_eq!(tunnel.profile.ssh_port, "2222");
    assert!(tunnel.profile.fallback.is_empty() && !tunnel.profile.keep_awake);
    assert!(tunnel.awake_user.is_none() && !tunnel.hp() && !tunnel.profile.mute_on_connect);
    assert_eq!(tunnel.plan().unwrap().main.label(), "[::1]:5900");
    #[cfg(not(feature = "legacy"))]
    {
        use ard_core::FrameQuality::*;
        for quality in [FullColor, ReducedColor, Gray16, Halftone, Adaptive] {
            app.profile.quality = Some(quality);
            let plan = open(&app, true).plan().unwrap();
            assert_eq!(plan.profile.quality, Some(quality));
        }
    }
    assert_eq!(fs::read(path).unwrap(), old);
}
