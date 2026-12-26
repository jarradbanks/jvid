use super::*;

#[test]
fn action_bar_is_present_without_dropped_files_in_editor_and_welcome() {
    let mut h = plain_harness();
    for welcome in [true, false] {
        h.state_mut().on_welcome = welcome;
        h.run();
        for label in ["Close", "Maximize", "Minimize"] {
            assert!(
                h.query_by_label(label).is_some(),
                "{label} on welcome={welcome}"
            );
        }
        if !welcome {
            assert!(h.query_by_label("File").is_some());
            assert!(h.query_by_label("Untitled").is_some());
            assert!(h.query_by_label("Undo").is_none() && h.query_by_label("Redo").is_none());
        }
    }
}

pub(super) fn pointer_click(h: &mut Harness<'_, App>, at: egui::Pos2) {
    h.hover_at(at);
    h.run_steps(2);
    for pressed in [true, false] {
        h.event(egui::Event::PointerButton {
            pos: at,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        });
        h.step();
    }
}

#[test]
fn window_glyphs_survive_live_language_switches() {
    if crate::test_util::isolate_locale() {
        return;
    }
    let mut h = plain_harness();
    for language in ["nl", "de", "ja", "en"] {
        j_ui::i18n::set_language(language);
        h.run_steps(4);
        h.ctx.fonts_mut(|fonts| {
            assert_eq!(
                fonts.definitions().families[&egui::FontFamily::Proportional][0],
                "inter"
            );
            for glyph in ['\u{E120}', '\u{E16B}', '\u{E0A2}'] {
                assert!(
                    fonts.has_glyph(&theme::icon_font(), glyph),
                    "{language}: {glyph}"
                );
            }
        });
    }
}

#[test]
fn action_bar_controls_fit_long_names_and_every_translation() {
    if crate::test_util::isolate_locale() {
        return;
    }
    let project = "A very long project name with highlights and a translated title 試合 ".repeat(6);
    for language in j_ui::i18n::LANGUAGES {
        j_ui::i18n::set_language(language);
        for (size, scale) in configs().chain(SCALES.map(|scale| ([960.0, 600.0], scale))) {
            let mut h = builder(size, scale).build_eframe(|cc| App::new(cc, &Default::default()));
            h.state_mut().on_welcome = false;
            h.state_mut().path = Some(PathBuf::from(format!("{project}.jvid")));
            h.state_mut().history.mark_unsaved();
            h.run();
            let labels = [
                tr!("menu.file"),
                tr!("menu.edit"),
                tr!("menu.timeline"),
                tr!("menu.help"),
                &project,
                tr!("export.export"),
                tr!("window.minimize"),
                tr!("window.maximize"),
                tr!("window.close"),
            ];
            let bounds = Rect::from_min_size(egui::Pos2::ZERO, vec2(size[0], size::APP_BAR));
            let rects: Vec<_> = labels
                .iter()
                .map(|label| {
                    let rect = h
                        .get_by_role_and_label(egui::accesskit::Role::Button, label)
                        .rect();
                    assert!(
                        bounds.contains_rect(rect),
                        "{language} {size:?} @{scale}: {label}: {rect:?}"
                    );
                    assert!(
                        (rect.center().y - size::APP_BAR / 2.0).abs() <= 1.0,
                        "{label}: {rect:?}"
                    );
                    rect
                })
                .collect();
            for (index, rect) in rects.iter().enumerate() {
                for other in &rects[index + 1..] {
                    assert!(
                        !rect.intersects(*other),
                        "{language} {size:?} @{scale}: {rect:?} / {other:?}"
                    );
                }
            }
        }
    }
}

#[test]
fn window_buttons_and_unused_bar_space_send_native_commands() {
    let mut h = plain_harness();
    for welcome in [true, false] {
        h.state_mut().on_welcome = welcome;
        h.run();
        for (label, expected) in [
            ("Minimize", ViewportCommand::Minimized(true)),
            ("Maximize", ViewportCommand::Maximized(true)),
            ("Close", ViewportCommand::Close),
        ] {
            let at = h.get_by_label(label).rect().center();
            pointer_click(&mut h, at);
            assert!(
                h.output().viewport_output[&egui::ViewportId::ROOT]
                    .commands
                    .contains(&expected),
                "{label}"
            );
        }
        let at = egui::pos2(700.0, size::APP_BAR / 2.0);
        h.input_mut().time = Some(h.ctx.input(|input| input.time) + 1.0);
        pointer_click(&mut h, at);
        pointer_click(&mut h, at);
        assert!(
            h.output().viewport_output[&egui::ViewportId::ROOT]
                .commands
                .contains(&ViewportCommand::Maximized(true))
        );
        h.input_mut().time = Some(h.ctx.input(|input| input.time) + 1.0);
        h.hover_at(at);
        h.run_steps(2);
        h.drag_at(at);
        h.step();
        h.hover_at(at + vec2(20.0, 0.0));
        h.step();
        assert!(
            h.output().viewport_output[&egui::ViewportId::ROOT]
                .commands
                .contains(&ViewportCommand::StartDrag)
        );
        h.drop_at(at);
        h.run();
    }
}

#[test]
fn welcome_actions_stay_inside_the_window_at_minimum_size() {
    if crate::test_util::isolate_locale() {
        return;
    }
    for language in j_ui::i18n::LANGUAGES {
        j_ui::i18n::set_language(language);
        for scale in SCALES {
            let mut h =
                builder([960.0, 600.0], scale).build_eframe(|cc| App::new(cc, &Default::default()));
            h.state_mut().welcome.tour = true;
            h.run();
            let bounds =
                Rect::from_min_max(egui::pos2(0.0, size::APP_BAR), egui::pos2(960.0, 600.0));
            let import = h
                .get_by_role_and_label(egui::accesskit::Role::Button, tr!("action.import"))
                .rect();
            let content_bottom = 600.0 - j_ui::tokens::size::HEADER - j_ui::tokens::space::S12;
            assert!(
                import.bottom() <= content_bottom,
                "{language} @{scale}: import is clipped by its card: {import:?}"
            );
            for label in [
                tr!("menu.new_project"),
                tr!("welcome.open_project"),
                tr!("action.import"),
                tr!("welcome.tour"),
                tr!("welcome.no_tour"),
            ] {
                let rect = h
                    .get_by_role_and_label(egui::accesskit::Role::Button, label)
                    .rect();
                assert!(
                    bounds.contains_rect(rect),
                    "{language} @{scale}: {label}: {rect:?}"
                );
            }
        }
    }
}

#[test]
fn preferences_soft_footer_keeps_its_bottom_inset() {
    for scale in SCALES {
        let mut h =
            builder([960.0, 600.0], scale).build_eframe(|cc| App::new(cc, &Default::default()));
        h.state_mut().on_welcome = false;
        h.state_mut().preferences.open(Vec::new(), None);
        h.run();
        let done = h.get_by_label("Done").rect();
        let modal = j_ui::test_support::area_rects(&h.ctx)
            .into_iter()
            .find(|(_, rect)| rect.contains_rect(done))
            .unwrap()
            .1;
        assert!(
            modal.bottom() - done.bottom() >= 16.0,
            "{modal:?} / {done:?}"
        );
        assert_eq!(done.height(), 36.0);
    }
}

#[test]
fn action_bar_queue_and_popups_fit_at_minimum_size() {
    if crate::test_util::isolate_locale() {
        return;
    }
    for language in j_ui::i18n::LANGUAGES {
        j_ui::i18n::set_language(language);
        for scale in SCALES {
            let mut h =
                builder([960.0, 600.0], scale).build_eframe(|cc| App::new(cc, &Default::default()));
            h.state_mut().on_welcome = false;
            h.state_mut().path = Some(PathBuf::from(format!(
                "{}.jvid",
                "Long project name ".repeat(30)
            )));
            let (sender, receiver) = std::sync::mpsc::channel();
            let handle =
                h.state()
                    .exports
                    .submit("window-test", jvid_jobs::Priority::Interactive, |_| {});
            h.state_mut().queue.push(
                "queue-test.mp4".into(),
                "Test".into(),
                Time(0),
                (handle, receiver),
            );
            h.run_steps(4);
            let queue = h.get_by_label(tr!("export.queue")).rect();
            let project = h.get_by_label(&h.state().name()).rect();
            assert!(!queue.intersects(project));
            for label in [
                tr!("menu.file"),
                tr!("menu.edit"),
                tr!("menu.timeline"),
                tr!("menu.help"),
                tr!("export.queue"),
            ] {
                let existing = j_ui::test_support::area_rects(&h.ctx);
                let at = h
                    .get_by_role_and_label(egui::accesskit::Role::Button, label)
                    .rect()
                    .center();
                pointer_click(&mut h, at);
                h.run_steps(4);
                let areas = j_ui::test_support::area_rects(&h.ctx);
                let popup = areas
                    .iter()
                    .find(|(id, _)| existing.iter().all(|(open, _)| id != open))
                    .unwrap_or_else(|| panic!("{language} @{scale}: {label} did not open"));
                assert!(
                    popup.1.top() >= size::APP_BAR,
                    "{language} @{scale}: {label}: {popup:?}"
                );
                for (_, rect) in areas {
                    assert!(
                        h.ctx.content_rect().contains_rect(rect),
                        "{language} @{scale}: {label}: {rect:?}"
                    );
                }
                if label == tr!("menu.edit") {
                    let preferences = h.get_by_label(tr!("menu.preferences")).rect();
                    assert!(h.ctx.content_rect().contains_rect(preferences));
                }
                h.key_press(egui::Key::Escape);
                h.run_steps(2);
            }
            pointer_click(&mut h, project.center());
            h.run_steps(4);
            assert!(h.query_by_label(tr!("menu.project_settings")).is_some());
            assert!(
                h.ctx
                    .content_rect()
                    .contains_rect(h.get_by_label(tr!("menu.project_settings")).rect())
            );
            drop(sender);
        }
    }
}

#[test]
fn media_actions_fit_every_translation_at_minimum_size() {
    if crate::test_util::isolate_locale() {
        return;
    }
    for language in j_ui::i18n::LANGUAGES {
        j_ui::i18n::set_language(language);
        for scale in SCALES {
            let mut h =
                builder([960.0, 600.0], scale).build_eframe(|cc| App::new(cc, &Default::default()));
            h.state_mut().on_welcome = false;
            h.run();
            let import = h
                .get_by_role_and_label(egui::accesskit::Role::Button, tr!("action.import"))
                .rect();
            let solid = h
                .get_by_role_and_label(egui::accesskit::Role::Button, tr!("bin.add_solid"))
                .rect();
            if import.center().y == solid.center().y {
                assert!(import.right() <= solid.left(), "{language} @{scale}");
            } else {
                assert!(import.bottom() <= solid.top(), "{language} @{scale}");
                assert!((import.left() - solid.left()).abs() < 1.0);
                assert!((import.right() - solid.right()).abs() < 1.0);
            }
            let bounds = h.ctx.content_rect();
            assert!(bounds.contains_rect(import) && bounds.contains_rect(solid));
            let control = j_ui::tokens::size::CONTROL;
            assert_eq!(import.height(), control);
            assert_eq!(solid.height(), control);
            assert!(import.width() >= control);
        }
    }
}

#[test]
fn window_restore_and_native_resize_commands_follow_viewport_state() {
    let mut h = plain_harness();
    h.input_mut()
        .viewports
        .get_mut(&egui::ViewportId::ROOT)
        .unwrap()
        .maximized = Some(true);
    h.run();
    let at = h.get_by_label("Restore").rect().center();
    pointer_click(&mut h, at);
    assert!(
        h.output().viewport_output[&egui::ViewportId::ROOT]
            .commands
            .contains(&ViewportCommand::Maximized(false))
    );
    h.input_mut()
        .viewports
        .get_mut(&egui::ViewportId::ROOT)
        .unwrap()
        .maximized = Some(false);
    h.run();
    for (at, direction) in [
        (egui::pos2(1.0, 300.0), egui::ResizeDirection::West),
        (egui::pos2(1279.0, 300.0), egui::ResizeDirection::East),
        (egui::pos2(640.0, 1.0), egui::ResizeDirection::North),
        (egui::pos2(640.0, 719.0), egui::ResizeDirection::South),
        (egui::pos2(1.0, 1.0), egui::ResizeDirection::NorthWest),
        (egui::pos2(1279.0, 1.0), egui::ResizeDirection::NorthEast),
        (egui::pos2(1.0, 719.0), egui::ResizeDirection::SouthWest),
        (egui::pos2(1279.0, 719.0), egui::ResizeDirection::SouthEast),
    ] {
        h.hover_at(at);
        h.run();
        h.drag_at(at);
        h.step();
        let expected = ViewportCommand::BeginResize(direction);
        let started = h.output().viewport_output[&egui::ViewportId::ROOT]
            .commands
            .contains(&expected);
        h.hover_at(at + vec2(12.0, 12.0));
        h.step();
        assert!(
            started
                || h.output().viewport_output[&egui::ViewportId::ROOT]
                    .commands
                    .contains(&expected),
            "{direction:?}"
        );
        h.drop_at(at);
        h.run();
    }
}

#[test]
fn custom_close_reuses_dirty_project_save_and_cancel_handling() {
    let mut h = plain_harness();
    h.state_mut().on_welcome = false;
    h.state_mut().history.mark_unsaved();
    h.run();
    let at = h.get_by_label("Close").rect().center();
    pointer_click(&mut h, at);
    assert!(!h.state().closing);
    h.input_mut()
        .viewports
        .get_mut(&egui::ViewportId::ROOT)
        .unwrap()
        .events
        .push(egui::ViewportEvent::Close);
    h.step();
    assert_eq!(h.state().prompts, [Prompt::Discard(Then::Close)]);
    assert!(!h.state().closing);
    let prompt = h.state_mut().prompts.remove(0);
    h.state_mut().answer(prompt, 1);
    assert!(!h.state().closing && h.state().history.is_dirty());
    let dir = tempfile::tempdir().unwrap();
    h.state_mut().path = Some(dir.path().join("missing/project.jvid"));
    h.state_mut().answer(Prompt::Discard(Then::Close), 0);
    assert!(!h.state().closing && h.state().history.is_dirty());
    h.state_mut().path = Some(dir.path().join("saved.jvid"));
    h.state_mut().answer(Prompt::Discard(Then::Close), 0);
    assert!(h.state().closing && !h.state().history.is_dirty());
}

#[test]
fn compact_workspaces_keep_header_geometry_at_all_sizes_and_scales() {
    if !gpu() {
        return;
    }
    for (size, scale) in configs().chain(SCALES.map(|scale| ([960.0, 600.0], scale))) {
        let mut h = harness(size, scale);
        for workspace in [Builtin::Editing, Builtin::Captions, Builtin::Audio] {
            h.state_mut().apply_workspace(workspace);
            h.run_steps(4);
            let shot = Shot::take(&mut h, format!("{workspace:?} {size:?} @{scale}"));
            for row in shot.rows() {
                let (_, first) = row[0];
                let divider = shot.column(first)[0];
                let baseline = shot.label(first).2;
                for (_, rect) in row {
                    assert!(
                        h.ctx.content_rect().contains_rect(rect),
                        "{}: {rect:?}",
                        shot.ctx
                    );
                    assert_eq!(shot.column(rect)[0], divider, "{}", shot.ctx);
                    assert_eq!(shot.label(rect).2, baseline, "{}", shot.ctx);
                    assert_eq!(
                        divider.1,
                        1,
                        "{}: {first:?} {:?}",
                        shot.ctx,
                        shot.column(first)
                    );
                }
            }
        }
    }
}

#[test]
fn soft_theme_files_reload_and_invalid_edits_keep_the_last_palette() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("editor.toml");
    std::fs::write(&path, "panel = \"#152235\"\nblue_soft = \"#253951\"\n").unwrap();
    let mut h = plain_harness();
    h.state_mut().on_welcome = false;
    h.state_mut().theme = j_ui::themes::LiveTheme::new(path.to_str().unwrap());
    h.run_steps(4);
    assert_eq!(color::panel(), Color32::from_rgb(0x15, 0x22, 0x35));
    assert_eq!(
        j_ui::tokens::color::blue_soft(),
        Color32::from_rgb(0x25, 0x39, 0x51)
    );
    std::fs::write(&path, "panel = \"#213141\"\n").unwrap();
    h.input_mut().time = Some(h.ctx.input(|input| input.time) + 2.0);
    h.run_steps(4);
    let previous = color::panel();
    assert_eq!(previous, Color32::from_rgb(0x21, 0x31, 0x41));
    std::fs::write(&path, "unknown_token = \"#FFFFFF\"\n").unwrap();
    h.input_mut().time = Some(h.ctx.input(|input| input.time) + 2.0);
    h.run_steps(4);
    assert_eq!(color::panel(), previous);
    assert!(!h.state().toasts.is_empty());
    for (name, contents) in j_ui::themes::BUNDLED {
        let path = dir.path().join(name);
        std::fs::write(&path, contents).unwrap();
        h.state_mut().theme = j_ui::themes::LiveTheme::new(path.to_str().unwrap());
        h.run_steps(4);
        assert_eq!(color::panel(), j_ui::themes::load(&path).unwrap().panel);
    }
}

#[test]
#[ignore = "writes migration review captures; set JVID_SOFT_CAPTURES"]
fn soft_migration_captures() {
    let dir = PathBuf::from(std::env::var_os("JVID_SOFT_CAPTURES").unwrap());
    std::fs::create_dir_all(&dir).unwrap();
    assert!(gpu());
    for (size, scale) in configs().chain(SCALES.map(|scale| ([960.0, 600.0], scale))) {
        let mut h = harness(size, scale);
        if scale == 1.0 {
            h.get_by_role_and_label(egui::accesskit::Role::Button, tr!("menu.edit"))
                .click();
            h.run_steps(4);
            assert!(h.query_by_label(tr!("menu.preferences")).is_some());
            h.render()
                .unwrap()
                .save(dir.join(format!("Edit-{}x{}.png", size[0], size[1])))
                .unwrap();
            h.key_press(egui::Key::Escape);
            h.run_steps(2);
            h.hover_at(egui::pos2(size[0] / 2.0, size[1] / 2.0));
        }
        for workspace in [Builtin::Editing, Builtin::Captions, Builtin::Audio] {
            h.state_mut().apply_workspace(workspace);
            h.run_steps(4);
            let file = format!("{workspace:?}-{}x{}-{scale}x.png", size[0], size[1]);
            h.render().unwrap().save(dir.join(file)).unwrap();
        }
        h.state_mut().on_welcome = true;
        h.state_mut().welcome.tour = true;
        h.run_steps(4);
        h.render()
            .unwrap()
            .save(dir.join(format!("Welcome-{}x{}-{scale}x.png", size[0], size[1])))
            .unwrap();
    }
    let mut h = harness([960.0, 600.0], 1.5);
    for theme in ["dark", "light", "high-contrast"] {
        h.state_mut().theme = j_ui::themes::LiveTheme::new(theme);
        h.state_mut().theme_setting = theme.into();
        h.state_mut().preferences.open(Vec::new(), None);
        h.run_steps(4);
        h.render()
            .unwrap()
            .save(dir.join(format!("Preferences-{theme}.png")))
            .unwrap();
    }
    h.get_by_label(tr!("settings.done")).click();
    h.run();
    assert!(!h.state().preferences.is_open());
    h.state_mut().theme = j_ui::themes::LiveTheme::new("dark");
    j_ui::i18n::set_language("nl");
    h.state_mut().on_welcome = true;
    h.state_mut().welcome.tour = true;
    h.run_steps(4);
    h.render()
        .unwrap()
        .save(dir.join("Welcome-nl-minimum.png"))
        .unwrap();
    j_ui::i18n::set_language("de");
    h.state_mut().on_welcome = false;
    h.state_mut().path = Some(PathBuf::from(format!(
        "{}.jvid",
        "Ein sehr langer Projektname ".repeat(20)
    )));
    h.state_mut().history.mark_unsaved();
    let (_sender, receiver) = std::sync::mpsc::channel();
    let handle = h
        .state()
        .exports
        .submit("capture", jvid_jobs::Priority::Interactive, |_| {});
    h.state_mut().queue.push(
        "capture.mp4".into(),
        "Test".into(),
        Time(0),
        (handle, receiver),
    );
    h.run_steps(4);
    h.render()
        .unwrap()
        .save(dir.join("Action-Bar-de-long-queued.png"))
        .unwrap();
    j_ui::i18n::set_language("en");
}

/// Compare the painted icon with a capital in the neighbouring label's actual font.
fn icon_offset(h: &Harness<'_, impl Sized>, glyph: &str, label: &str) -> f32 {
    let bounds = h.ctx.content_rect();
    let icon = painted_label(h, glyph, bounds);
    let text = painted_label(h, label, bounds);
    let format = text.galley.job.sections[0].format.clone();
    let cap = h
        .ctx
        .debug_painter()
        .layout_job(egui::text::LayoutJob::simple_format('H'.into(), format));
    let scale = h.ctx.pixels_per_point();
    let center =
        |y: f32, galley: &egui::Galley| (y * scale).round() + galley.mesh_bounds.center().y * scale;
    center(icon.pos.y, &icon.galley) - center(text.pos.y, &cap)
}

fn queue_icon_offset(scale: f32, menu: bool) -> f32 {
    use crate::export::queue::{self, Row, Status};

    let rows = [Row {
        path: "Intro.mp4".into(),
        preset: "HD".into(),
        duration: Time(0),
        size: None,
        status: Status::Done,
    }];
    let mut fresh = true;
    let mut h = Harness::builder()
        .with_size([720.0, 240.0])
        .with_pixels_per_point(scale)
        .build_ui(move |ui| {
            if crate::test_util::install_theme(ui, &mut fresh) {
                return;
            }
            if menu {
                queue::menu(ui, &rows, false, "");
            } else {
                queue::panel(ui, &rows, false, true);
            }
        });
    h.run();
    let label = if menu { "Intro.mp4" } else { "Done" };
    icon_offset(&h, icon::CIRCLE_CHECK, label)
}

#[test]
fn label_baselines_and_icon_centres() {
    if !gpu() {
        return;
    }
    for (size, scale) in configs() {
        let mut h = harness(size, scale);
        let baseline = |label: &str| {
            let text = painted_label(&h, label, h.ctx.content_rect());
            let row = &text.galley.rows[0];
            // The painter snaps the origin separately from the glyphs.
            let origin = (text.pos.y * scale).round();
            origin + ((row.pos.y + row.glyphs[0].pos.y) * scale).round()
        };
        for (first, second) in [
            ("All Media", "Bins"),
            ("Bins", "Filters"),
            ("Import", "Add Solid"),
            ("Source", "Program"),
        ] {
            assert_eq!(
                baseline(first),
                baseline(second),
                "{first} / {second} at {size:?} {scale}x"
            );
        }
        let app = h.state_mut();
        let clip = crate::playback::tests::add_solid(&mut app.history, [1.0; 4], Time(0));
        app.timeline
            .select_clip(app.history.project().sequence(), clip);
        h.run();
        let slider = h
            .get_by_role_and_label(egui::accesskit::Role::Slider, "Rotation")
            .rect();
        let key = h.get_by_label("Animate Rotation").rect();
        let offset = (slider.center().y - key.center().y) * scale;
        assert!(
            offset.abs() <= 1.0,
            "Rotation at {size:?} {scale}x: {offset}px"
        );

        h.state_mut().preferences.open(Vec::new(), None);
        h.run();
        for (label, glyph) in [("General", icon::SLIDERS), ("Audio", icon::MIC)] {
            let rect = h
                .get_by_role_and_label(egui::accesskit::Role::Button, label)
                .rect();
            let text = painted_label(&h, glyph, rect);
            let ink = (text.pos.y * scale).round() + text.galley.mesh_bounds.center().y * scale;
            let offset = ink - rect.center().y * scale;
            assert!(
                offset.abs() <= 1.0,
                "{label} at {size:?} {scale}x: {offset}px"
            );
        }
    }

    let mut misaligned = Vec::new();
    for scale in SCALES {
        use jvid_core::media_library::LibraryEdit;
        let mut h = harness([1280., 720.], scale);
        let app = h.state_mut();
        crate::playback::tests::add_solid(&mut app.history, [1.0; 4], Time(0));
        let bin = LibraryEdit::CreateBin {
            name: "Recordings".into(),
        };
        app.history.apply(Command::EditMediaLibrary(bin)).unwrap();
        h.run();
        h.get_by_label("Bins").click();
        h.run();
        // Keep this double click separate from the Bins tab click.
        h.input_mut().time = Some(h.ctx.input(|i| i.time) + 1.0);
        h.get_by_label("Recordings").click();
        h.get_by_label("Recordings").click();
        h.run();
        let offsets = [
            ("Finished export", queue_icon_offset(scale, true)),
            ("Status chip", queue_icon_offset(scale, false)),
            ("Track lock", icon_offset(&h, icon::LOCK, "V1")),
            ("Track eye", icon_offset(&h, icon::EYE, "S")),
            (
                "Breadcrumb",
                icon_offset(&h, icon::CHEVRON_RIGHT, "Recordings"),
            ),
        ];
        for (name, dy) in offsets {
            if dy.abs() > 1.0 {
                misaligned.push((scale, name, dy));
            }
        }
    }
    assert!(
        misaligned.is_empty(),
        "Icon offsets in physical pixels: {misaligned:?}"
    );
}

#[test]
fn nested_menus_paint_the_icon_font_chevron() {
    if !gpu() {
        return;
    }
    let mut h = bin_harness();
    let check = |h: &Harness<'_, App>, label: &str| {
        let rect = h.get_by_label_contains(label).rect();
        assert!(!h.output().shapes.iter().any(|shape| {
            matches!(&shape.shape, egui::Shape::Text(text) if text.galley.text() == egui::containers::menu::SubMenuButton::RIGHT_ARROW)
        }), "{label} uses the default menu arrow");
        painted_label(h, icon::CHEVRON_RIGHT, rect);
    };
    h.get_by_label("Help").click();
    h.run();
    check(&h, "Tutorials");
    h.key_press(egui::Key::Escape);
    h.run();
    h.get_by_label("arena_01.mkv").click_secondary();
    h.run();
    check(&h, "Move to Bin");
}
