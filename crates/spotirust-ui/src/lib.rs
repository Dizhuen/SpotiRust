//! `spotirust-ui`: SpotiRust TV 10-foot living-room UI, LG Magic Remote navigation state machine,
//! GLES2 `DrawCmd` emitter, and 1920×1080 software PNG renderer.

pub mod dynamic_font;
pub mod font_atlas;
pub mod icon_atlas;
pub mod render;
pub mod software;
pub mod state;
pub mod theme;

pub use render::{
    artwork_texture_id, build_ui_draw_list, build_ui_draw_list_into,
    build_ui_draw_list_into_with_lang,
};
pub use software::{
    encode_png_rgba, render_all_demo_screens, SoftwareRenderer, RENDER_1080P_H, RENDER_1080P_W,
};
pub use state::{
    CollectionDetailState, FocusZone, LibraryTab, ResolvedSearchItem, ScreenId, SearchFilter,
    UiAction, UiState, RAIL_SCREENS,
};

#[cfg(test)]
mod tests {
    use super::*;
    use spotirust_webos::{DrawCmd, PlatformEvent, RemoteKey};

    #[test]
    fn test_all_11_screens_emit_valid_draw_cmds() {
        for &screen in &ScreenId::ALL {
            let st = UiState::demo_for_screen(screen);
            let cmds = build_ui_draw_list(&st);
            assert!(
                !cmds.is_empty(),
                "Screen {:?} must emit non-empty DrawCmd list",
                screen
            );
            let has_text = cmds.iter().any(|c| matches!(c, DrawCmd::Text { .. }));
            assert!(has_text, "Screen {:?} must render text", screen);
        }

        // Jam and Login must emit QrMatrix
        let jam_cmds = build_ui_draw_list(&UiState::demo_for_screen(ScreenId::Jam));
        assert!(jam_cmds.iter().any(|c| matches!(c, DrawCmd::QrMatrix { .. })));
        let login_cmds = build_ui_draw_list(&UiState::demo_for_screen(ScreenId::Login));
        assert!(login_cmds.iter().any(|c| matches!(c, DrawCmd::QrMatrix { .. })));
    }

    #[test]
    fn test_magic_remote_dpad_color_keys_and_back() {
        let mut st = UiState::demo_for_screen(ScreenId::Home);
        assert_eq!(st.focus, FocusZone::HomeShortcut(0));

        st.handle_event(PlatformEvent::Key(RemoteKey::Right));
        assert_eq!(st.focus, FocusZone::HomeShortcut(1));
        st.handle_event(PlatformEvent::Key(RemoteKey::Down));
        assert_eq!(st.focus, FocusZone::HomeShortcut(5));
        st.handle_event(PlatformEvent::Key(RemoteKey::Down));
        assert_eq!(st.focus, FocusZone::HomeShelf(0, 1));
        st.handle_event(PlatformEvent::Key(RemoteKey::Left));
        assert_eq!(st.focus, FocusZone::HomeShelf(0, 0));
        st.handle_event(PlatformEvent::Key(RemoteKey::Left));
        assert_eq!(st.focus, FocusZone::Rail(0));

        // Color keys: Red=Like, Green=Queue, Yellow=Lyrics, Blue=Devices
        let a_red = st.handle_event(PlatformEvent::Key(RemoteKey::Red));
        assert_eq!(a_red, vec![UiAction::ToggleLike]);

        let a_green = st.handle_event(PlatformEvent::Key(RemoteKey::Green));
        assert_eq!(st.screen, ScreenId::Queue);
        assert_eq!(a_green, vec![UiAction::Navigate(ScreenId::Queue)]);

        let a_yellow = st.handle_event(PlatformEvent::Key(RemoteKey::Yellow));
        assert_eq!(st.screen, ScreenId::Lyrics);
        assert_eq!(a_yellow, vec![UiAction::Navigate(ScreenId::Lyrics)]);

        // Back from Lyrics pops navigation history to Queue
        st.handle_event(PlatformEvent::Key(RemoteKey::Back));
        assert_eq!(st.screen, ScreenId::Queue);

        let a_blue = st.handle_event(PlatformEvent::Key(RemoteKey::Blue));
        assert_eq!(st.screen, ScreenId::Devices);
        assert_eq!(a_blue, vec![UiAction::Navigate(ScreenId::Devices)]);
    }

    #[test]
    fn test_air_mouse_pointer_wheel_and_search_generation() {
        let mut st = UiState::demo_for_screen(ScreenId::Search);
        st.focus = FocusZone::SearchKey(0, 0); // 'A'
        let prev_gen = st.search_gen.current();
        let actions = st.handle_event(PlatformEvent::Key(RemoteKey::Enter));
        assert!(matches!(
            actions.first(),
            Some(UiAction::SearchQueryChanged { generation, .. }) if *generation == prev_gen + 1
        ));

        st.handle_event(PlatformEvent::Wheel(-2));
        assert!(st.target_scroll_y > 0.0);
        st.tick(0.1);
        assert!(st.scroll_y > 0.0);

        // Air-mouse click on Home item in Left Navigation Rail (x=40, y=110)
        let nav_actions = st.handle_event(PlatformEvent::PointerClick { x: 40, y: 110 });
        assert_eq!(st.screen, ScreenId::Home);
        assert_eq!(nav_actions, vec![UiAction::Navigate(ScreenId::Home)]);
    }

    #[test]
    fn test_software_renderer_1080p_and_png_header() {
        let renderer = SoftwareRenderer::new_1080p();
        let st = UiState::demo_for_screen(ScreenId::Home);
        let png = renderer.render_screen_png(&st);
        // Valid PNG signature + IHDR 1920x1080
        assert!(png.starts_with(&[137, 80, 78, 71, 13, 10, 26, 10]));
        assert_eq!(&png[12..16], b"IHDR");
        let w = u32::from_be_bytes([png[16], png[17], png[18], png[19]]);
        let h = u32::from_be_bytes([png[20], png[21], png[22], png[23]]);
        assert_eq!((w, h), (1920, 1080));
    }

    #[test]
    fn test_font_and_icon_atlases_preserved() {
        let alpha = font_atlas::decode_atlas_alpha();
        assert_eq!(
            alpha.len(),
            (font_atlas::ATLAS_W * font_atlas::ATLAS_H) as usize
        );
        assert!(font_atlas::find_glyph('A', false).is_some());

        let icons = icon_atlas::decode_icon_atlas();
        assert_eq!(
            icons.len(),
            (icon_atlas::ICON_ATLAS_W * icon_atlas::ICON_ATLAS_H) as usize
        );
    }

    #[test]
    fn test_render_all_11_demo_screens_to_png() {
        let out_dir = match std::env::var("SPOTIRUST_DUMP_SCREENS") {
            Ok(v) if !v.trim().is_empty() => std::path::PathBuf::from(v),
            _ => std::env::temp_dir().join("spotirust_ui_v4_test_screens"),
        };
        let files = render_all_demo_screens(&out_dir).expect("render_all_demo_screens");
        assert_eq!(files.len(), ScreenId::ALL.len());
        for path in files {
            let data = std::fs::read(&path).expect("read rendered png");
            assert!(data.starts_with(&[137, 80, 78, 71, 13, 10, 26, 10]));
        }
    }
}
