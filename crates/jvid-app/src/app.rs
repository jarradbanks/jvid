//! The editor window: the app bar, a dock of empty panel shells, and the file actions.

use std::borrow::Cow;
use std::collections::HashSet;
use std::path::{Path, PathBuf};

use crate::editor::panel::Panel;
use crate::editor::tokens::{color, size, space};
use egui::{Align, Align2, Frame, Layout, Margin, Stroke, Ui, UiBuilder, ViewportCommand, vec2};
use egui_dock::{DockArea, DockState, NodeIndex, TabViewer};
use j_ui::dialog::Dialog;
use j_ui::theme::{self, icon};
use j_ui::widgets::{Button, ButtonKind, State};
use jvid_core::history::{Command, History};
use jvid_core::model::{AssetId, MAX_NEST_DEPTH, ModelError, Project, ProjectSettings, TrackKind};
use jvid_core::time::Time;
use rfd::FileDialog;
use serde::{Deserialize, Serialize};

use crate::export::queue::Action as QueueAction;
use crate::export::{Error as ExportError, Request};
use crate::i18n::{tr, trn, verbatim};
use crate::import::Importer;
use crate::keymap::{self, Applicability, Keymap};
use crate::media_bin::MediaBin;
use crate::preview::{PROGRAM_ACTIONS, Preview, SOURCE_ACTIONS};
use crate::subtitles::Done;
use crate::timeline::{MARK_ACTIONS, Timeline, menus};
use crate::welcome::{self, Recent, Welcome};
use crate::workspaces::{Builtin, Panels, Workspaces};
use crate::{autosave, project_file, relink};
use eframe::egui_wgpu::wgpu;

pub(crate) mod brand;
pub(crate) mod menu;
mod recovery;
#[cfg(test)]
mod reel;
#[cfg(test)]
mod tests;
mod text_tools;
pub(crate) mod tutorial;
mod window;

#[cfg(test)]
const DOCK_KEY: &str = "dock";

#[cfg(test)]
mod media_library_routing_tests {
    use super::*;

    #[test]
    fn library_actions_share_focus_guards_undo_and_modal_input_ownership() {
        let mut app = App::restore(None);
        app.history = History::new(Project::default());
        app.history
            .apply(Command::AddAsset("clip.mov".into()))
            .unwrap();
        app.bin.reset_session();
        app.bin.select_only(AssetId(1));
        app.focus_panel(Tab::Timeline);
        assert!(
            !app.media_library_applicability("media_favorite")
                .is_enabled()
        );
        app.run_action("media_favorite", false);
        assert!(
            !app.history
                .project()
                .media_library()
                .entry(AssetId(1))
                .favorite
        );
        app.focus_panel(Tab::Media);
        app.bin.tab = 1;
        app.run_action("media_favorite", false);
        assert!(
            !app.history
                .project()
                .media_library()
                .entry(AssetId(1))
                .favorite
        );
        app.bin.tab = 0;
        app.run_action("media_favorite", false);
        assert!(
            app.history
                .project()
                .media_library()
                .entry(AssetId(1))
                .favorite
        );
        assert_eq!(
            app.dock.find_active_focused().map(|(_, tab)| *tab),
            Some(Tab::Media)
        );
        app.run_action("undo", false);
        assert!(
            !app.history
                .project()
                .media_library()
                .entry(AssetId(1))
                .favorite
        );
        app.run_action("media_new_bin", false);
        assert!(app.bin.library_naming());
        // Naming is inline, not a dialog; Delete Bin's confirmation is the modal.
        assert!(!app.modal_owns_input(&egui::Context::default()));
    }
}
const RECENT_KEY: &str = "recent";

/// One dock panel. Persisted by name in the saved layout.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Tab {
    Media,
    Preview,
    Inspector,
    Timeline,
    /// Opened from the Export menu's Show Render Queue; closable, unlike the others.
    RenderQueue,
    /// Opened from Timeline > Transcript; closable.
    Transcript,
    /// Marker-backed review; persisted name is additive to legacy tabs.
    Highlights,
    /// Editable subtitle rows; optional and closable.
    Captions,
}

impl Tab {
    /// The panel's title in the UI language.
    fn title(self) -> &'static str {
        match self {
            Tab::Media => tr!("panel.media"),
            Tab::Preview => tr!("panel.preview"),
            Tab::Inspector => tr!("panel.inspector"),
            Tab::Timeline => tr!("panel.timeline"),
            Tab::RenderQueue => tr!("export.queue"),
            Tab::Transcript => tr!("panel.transcript"),
            Tab::Highlights => tr!("highlights.review"),
            Tab::Captions => tr!("captions.title"),
        }
    }

    /// The panel's [`tutorial::anchor`].
    fn anchor(self) -> &'static str {
        match self {
            Tab::Media => "media",
            Tab::Preview => "preview",
            Tab::Inspector => "inspector",
            Tab::Timeline => "timeline",
            Tab::RenderQueue => "render_queue",
            Tab::Transcript => "transcript",
            Tab::Highlights => "highlights",
            Tab::Captions => crate::workspaces::CAPTIONS_PANEL_ID,
        }
    }
}

/// A preview view's title, by id: `source` or `program`.
fn view_title(id: &str) -> &'static str {
    match id {
        "source" => tr!("panel.source"),
        _ => tr!("panel.program"),
    }
}

pub fn run(
    settings: jvid_core::settings::Settings,
    flush_log: impl FnOnce() + Send + 'static,
) -> eframe::Result {
    let profile_root =
        jvid_paths::profile_root().map_err(|error| eframe::Error::AppCreation(Box::new(error)))?;
    // Here rather than in App::new, so tests and embedders pick their own language.
    j_ui::i18n::set_language(j_ui::i18n::resolve(&settings.language));
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title(verbatim("jvid"))
            .with_app_id("jvid")
            .with_decorations(false)
            .with_icon(app_icon())
            .with_inner_size([1280.0, 720.0])
            .with_maximized(true)
            .with_min_inner_size([960.0, 600.0]),
        renderer: eframe::Renderer::Wgpu,
        persistence_path: profile_root
            .and_then(|_| jvid_paths::config_dir().map(|d| d.join("window.ron"))),
        ..Default::default()
    };
    let update_install = std::sync::Arc::new(std::sync::Mutex::new(None));
    let pending = update_install.clone();
    let log: recovery::Log = std::sync::Arc::new(std::sync::Mutex::new(Some(Box::new(flush_log))));
    let result = recovery::run(options, log.clone(), move |cc, startup_path| {
        #[cfg(all(debug_assertions, feature = "debug-ui"))]
        j_ui_debug::install_from_env(&cc.egui_ctx, "jvid")?;
        #[cfg(all(debug_assertions, feature = "hot-reload"))]
        {
            let ctx = cc.egui_ctx.clone();
            subsecond::register_handler(std::sync::Arc::new(move || ctx.request_repaint()));
        }
        let mut app = App::new(cc, &settings);
        app.open_startup(startup_path);
        app.components.offer();
        app.updates
            .init(settings.automatic_update_checks, app.settings_path.clone());
        app.update_install = pending.clone();
        Ok(app)
    });
    if result.is_ok()
        && let Some(prepared) = update_install.lock().expect("update request").take()
        && let Err(e) = prepared.launch()
    {
        tracing::error!("Could not launch update helper: {e}");
        // The existing installation has not been changed; keep the failure visible next launch.
        if let Some(path) = crate::settings_file::path() {
            let _ = std::fs::write(path.with_file_name("update-result.txt"), e);
        }
    }
    result
}

pub struct App {
    history: History,
    /// Ownership of project-local editor state and asynchronous results.
    project_session: u64,
    editor_context: Option<egui::Context>,
    path: Option<PathBuf>,
    dock: DockState<Tab>,
    workspaces: Workspaces,
    /// A show/focus action also scrolls the requested dock tab into view.
    reveal_panel: Option<Tab>,
    /// The preview's views: one shows as a title, several as tabs.
    preview_views: &'static [&'static str],
    preview_active: usize,
    window_title: String,
    keymap: Keymap,
    importer: Importer,
    bin: MediaBin,
    preview: Preview,
    timeline: Timeline,
    speech_review: Option<crate::speech_review::Review>,
    /// Asset paths found missing when the project was opened; see [`relink::missing`].
    missing: HashSet<PathBuf>,
    /// Error toasts and the time each expires.
    toasts: Vec<(String, f64)>,
    welcome: Welcome,
    /// The welcome screen shows instead of the editor.
    on_welcome: bool,
    /// Match source: the next imported video sets the project's size and frame rate.
    match_source: bool,
    /// The next import also goes on the timeline: a media file opened at startup.
    place_import: bool,
    collection: crate::collect_project::Dialog,
    settings_dialog: crate::project_settings::SettingsDialog,
    components: crate::components::Components,
    preferences: crate::preferences::Preferences,
    updates: crate::updates::Updates,
    update_install: std::sync::Arc<std::sync::Mutex<Option<j_update::install::Prepared>>>,
    /// The `language` setting: `system` or a language code.
    language: String,
    /// The `input_device` setting: a device name, empty for the system default.
    input_device: String,
    /// The `reduce_motion` setting.
    reduce_motion: bool,
    /// The voiceover being recorded.
    take: Option<crate::record::Take>,
    /// The microphone backend, opened on the first take; tests swap in a fake.
    input: Option<Box<dyn jvid_audio::InputBackend>>,
    /// The `theme` setting: a built-in name or a theme file's path.
    theme_setting: String,
    theme: j_ui::themes::LiveTheme,
    keymap_editor: crate::keymap_editor::KeymapEditor,
    command_palette: crate::command_palette::CommandPalette,
    exports: jvid_jobs::Pool,
    export_dialog: crate::export::dialog::ExportDialog,
    versions_dialog: crate::export::versions::VersionsDialog,
    subtitle_export: crate::export::subtitles::SubtitleExport,
    autosave: crate::autosave::Autosave,
    queue: crate::export::queue::Queue,
    subtitles: crate::subtitles::Subtitles,
    transcript: crate::transcript::TranscriptPanel,
    highlight_review: crate::highlight_review::HighlightReview,
    captions: crate::caption_workspace::CaptionWorkspace,
    /// Dialogs waiting to be answered, the first one showing.
    prompts: Vec<Prompt>,
    /// The user chose to quit; the next close request goes through.
    closing: bool,
    /// The lesson running, in its own sandbox project.
    lesson: Option<tutorial::Run>,
    /// The `tutorials_done` setting: ids of the lessons finished.
    tutorials_done: Vec<String>,
    /// Where `settings.toml` is saved; `None` saves nothing.
    settings_path: Option<PathBuf>,
    /// Where the untitled project autosaves; see [`autosave::untitled`].
    untitled: Option<PathBuf>,
    // Last so a panic drops the editor before recovery exits ahead of wgpu teardown.
    recovery: recovery::Guard,
}

/// A question or error shown in an in-app [`Dialog`].
#[derive(Debug, PartialEq)]
enum Prompt {
    /// Unsaved changes: Save, Don't Save or Cancel, then `Then`.
    Discard(Then),
    /// Restore the autosave `auto`, newer than `path` (`None`: the untitled project).
    Restore {
        path: Option<PathBuf>,
        auto: PathBuf,
    },
    Error(String),
    /// Help > About: the version and the sample media credits.
    About,
    /// About > Third-Party Notices.
    Notices,
}

/// What runs once unsaved changes are saved or discarded.
#[derive(Debug, PartialEq)]
enum Then {
    New,
    Open,
    Recent(PathBuf),
    Close,
}

const TOAST_SECS: f64 = 6.0;

impl App {
    pub fn new(cc: &eframe::CreationContext<'_>, settings: &jvid_core::settings::Settings) -> Self {
        crate::editor::install(&cc.egui_ctx);
        cc.egui_ctx.add_plugin(tutorial::Blocker);
        jvid_media::hwdec::set_enabled(settings.hardware_decode);
        let mut app = Self::restore(cc.storage);
        app.editor_context = Some(cc.egui_ctx.clone());
        let caches = crate::media_bin::Caches::new(settings);
        app.bin = MediaBin::new(caches.clone());
        app.preview = Preview::new(cc.wgpu_render_state.as_ref());
        app.preview.set_proxies(caches.proxies.clone());
        app.set_recognition_cache(crate::transcript::Cache::new(caches.transcripts.clone()));
        app.highlight_review = crate::highlight_review::HighlightReview::new(caches.clone());
        app.timeline = Timeline::new(caches);
        app.theme = j_ui::themes::LiveTheme::new(&settings.theme);
        app.theme_setting = settings.theme.clone();
        app.language = settings.language.clone();
        app.input_device = settings.input_device.clone();
        app.reduce_motion = settings.reduce_motion;
        app.autosave.set_interval(std::time::Duration::from_secs(
            settings.autosave_secs.into(),
        ));
        app.tutorials_done = settings.tutorials_done.clone();
        app.welcome.tour = !settings.tour_offered;
        // Tests never write the real settings file; those that save set their own.
        app.settings_path = crate::settings_file::path().filter(|_| !cfg!(test));
        // Native startup owns network checks; constructing an embedded editor stays offline.
        app.updates.automatic = settings.automatic_update_checks;
        // Nor the real untitled autosave: one there opens every harness on a Restore prompt.
        app.untitled = autosave::untitled().filter(|_| !cfg!(test));
        crate::preferences::reduce_motion(&cc.egui_ctx, settings.reduce_motion);
        if let Some(auto) = app.untitled.as_deref().and_then(autosave::newer) {
            app.prompts.push(Prompt::Restore { path: None, auto });
        }
        app
    }

    /// Replace both speech tools' backing store together, including for isolated lessons/tests.
    fn set_recognition_cache(&mut self, cache: crate::transcript::Cache) {
        self.subtitles.store = cache.store.clone();
        self.transcript.cache = cache;
    }

    /// A new project in the dock layout saved last time, or the default one.
    fn restore(storage: Option<&dyn eframe::Storage>) -> Self {
        let (workspaces, dock) = crate::settings_file::load_workspaces(storage);
        let exports = jvid_jobs::Pool::new(1);
        // Titles share the UI's CJK faces, so the binary links one copy of them.
        jvid_render::text::set_faces(j_ui::theme::CJK_FACES.map(|(_, b)| b).to_vec());
        // The system font scan can take seconds; done here, the first text frame doesn't stall.
        exports.submit("fonts", jvid_jobs::Priority::Preview, |_| {
            jvid_render::text::warm()
        });
        let transcript = crate::transcript::TranscriptPanel::default();
        let mut subtitles = crate::subtitles::Subtitles::default();
        subtitles.store = transcript.cache.store.clone();
        Self {
            history: History::new(Project::default()),
            project_session: 0,
            editor_context: None,
            path: None,
            dock,
            workspaces,
            reveal_panel: None,
            preview_views: &["source", "program"],
            preview_active: 1,
            window_title: String::new(),
            keymap: keymap::load(),
            importer: Importer::media(),
            bin: MediaBin::default(),
            preview: Preview::new(None),
            timeline: Timeline::default(),
            speech_review: None,
            missing: HashSet::new(),
            toasts: Vec::new(),
            welcome: Welcome::new(
                storage
                    .and_then(|s| eframe::get_value(s, RECENT_KEY))
                    .unwrap_or_default(),
            ),
            on_welcome: true,
            match_source: false,
            place_import: false,
            collection: Default::default(),
            settings_dialog: Default::default(),
            components: Default::default(),
            preferences: Default::default(),
            updates: Default::default(),
            update_install: Default::default(),
            language: jvid_core::settings::Settings::default().language,
            input_device: String::new(),
            reduce_motion: false,
            take: None,
            input: None,
            theme_setting: "dark".into(),
            theme: j_ui::themes::LiveTheme::new("dark"),
            keymap_editor: Default::default(),
            command_palette: Default::default(),
            exports,
            export_dialog: Default::default(),
            versions_dialog: Default::default(),
            subtitle_export: Default::default(),
            autosave: Default::default(),
            queue: Default::default(),
            subtitles,
            captions: Default::default(),
            transcript,
            highlight_review: Default::default(),
            prompts: Vec::new(),
            closing: false,
            lesson: None,
            tutorials_done: Vec::new(),
            settings_path: None,
            untitled: None,
            recovery: Default::default(),
        }
    }

    /// Starts a fresh editor session while keeping user layout and disk cache services.
    /// Result channels are detached rather than joining old workers on the UI thread.
    fn reset_project_session(&mut self) {
        self.project_session += 1;
        self.importer.reset_session(self.project_session);
        self.timeline.reset_session();
        self.preview.reset_session();
        self.speech_review = None;
        self.bin.reset_session();
        self.transcript.reset_session();
        self.highlight_review.reset_session();
        self.subtitles.close();
        self.settings_dialog = Default::default();
        self.export_dialog = Default::default();
        self.versions_dialog = Default::default();
        self.subtitle_export = Default::default();
        self.autosave.reset_session();
        self.preview_active = 1;
        self.prompts.clear();
        self.toasts.clear();
        self.closing = false;
        // Widget edits/gestures also hold clip IDs (canvas text, masks, inspector fields).
        // The dock layout and application preferences live outside this widget memory.
        if let Some(ctx) = &self.editor_context {
            ctx.data_mut(|d| d.clear());
            ctx.memory_mut(|m| {
                if let Some(id) = m.focused() {
                    m.surrender_focus(id);
                }
            });
            ctx.stop_dragging();
            egui::Popup::close_all(ctx);
        }
    }

    /// The common successful New/Open/recovery replacement boundary. Loading happens first,
    /// so an unreadable project leaves the current history, jobs and editing context intact.
    fn replace_project(
        &mut self,
        project: Project,
        path: Option<PathBuf>,
        match_source: bool,
    ) -> bool {
        if !self.leave_project() {
            return false;
        }
        self.reset_project_session();
        self.missing = relink::missing(&project);
        self.history = History::new(project);
        self.captions = Default::default();
        self.path = path;
        self.match_source = match_source;
        self.place_import = false;
        self.on_welcome = false;
        true
    }

    /// Replaces the project with an empty one; `None` settings is Match source.
    fn new_project(&mut self, settings: Option<ProjectSettings>) {
        let match_source = settings.is_none();
        let mut history = History::new(Project::default());
        if let Some(s) = settings {
            let _ = history.apply(Command::SetSettings(s));
        }
        self.replace_project(history.project().clone(), None, match_source);
    }

    fn open_startup(&mut self, path: Option<PathBuf>) {
        if let Some(path) = path {
            // An explicit project takes precedence over the untitled recovery offer.
            self.prompts
                .retain(|p| !matches!(p, Prompt::Restore { path: None, .. }));
            if path
                .extension()
                .is_some_and(|e| e.eq_ignore_ascii_case("jvid"))
            {
                if !path.exists()
                    && let Some(auto) = autosave::newer(&path)
                {
                    self.prompts.push(Prompt::Restore {
                        path: Some(path),
                        auto,
                    });
                    return;
                }
                self.open(path);
            } else {
                // A media file (jplay's Open in jvid): a Match Source project with it on the timeline.
                self.new_project(None);
                self.place_import = true;
                self.import([path]);
            }
        }
    }

    fn open(&mut self, path: PathBuf) {
        match project_file::load(&path) {
            Ok(project) => {
                if !self.replace_project(project, Some(path.clone()), false) {
                    return;
                }
                welcome::remember(
                    &mut self.welcome.recent,
                    Recent::of(&path, self.history.project()),
                );
                if let Some(auto) = autosave::newer(&path) {
                    self.prompts.push(Prompt::Restore {
                        path: Some(path),
                        auto,
                    });
                }
            }
            Err(e) => self.error(tr!("app.open_failed", path = path.display(), error = e)),
        }
    }

    fn welcome_action(&mut self, action: welcome::Action) {
        match action {
            welcome::Action::New(settings) => self.new_project(settings),
            welcome::Action::Open => self.file_action(FileAction::Open),
            welcome::Action::OpenRecent(path) => self.open(path),
            welcome::Action::Import => {
                if let Some(paths) = FileDialog::new()
                    .set_title(tr!("app.import_title"))
                    .pick_files()
                {
                    self.new_project(None);
                    self.import(paths);
                }
            }
            welcome::Action::Tour => self.start_lesson(&tutorial::LESSONS[0]),
            welcome::Action::DeclineTour => self.tour_offered(),
        }
    }

    fn name(&self) -> String {
        self.path
            .as_deref()
            .and_then(|p| p.file_stem())
            .map_or(tr!("app.untitled").into(), |s| {
                s.to_string_lossy().into_owned()
            })
    }

    fn app_bar(&mut self, ui: &mut Ui) {
        let bounds = ui.max_rect();
        let bar = bounds.shrink2(vec2(space::S16, 0.0));
        menu::bar_rule(ui, bounds);
        let mark = egui::Rect::from_center_size(
            bar.left_center() + vec2(18.0, 0.0),
            egui::Vec2::splat(36.0),
        );
        brand::mark(ui, mark);

        if self.on_welcome {
            let right = ui
                .scope_builder(
                    UiBuilder::new()
                        .max_rect(bar)
                        .layout(Layout::right_to_left(Align::Center)),
                    |ui| {
                        window::buttons(ui);
                        ui.cursor().right()
                    },
                )
                .inner;
            window::drag_area(ui, "welcome_drag", bar.with_max_x(right));
            return;
        }

        tutorial::anchor(ui.ctx(), "appbar", bar);
        window::drag_area(ui, "brand_drag", bar.with_max_x(mark.right()));
        menu::divider(ui, bar, mark.right() + space::S8);
        let file = self.file_menu(ui, mark.right() + space::S16);
        let edit = self.edit_menu(ui, file + space::S4);
        let timeline = self.timeline_menu(ui, edit + space::S4);
        let left = self.help_menu(ui, timeline + space::S4);
        let right = ui
            .scope_builder(
                UiBuilder::new()
                    .max_rect(bar)
                    .layout(Layout::right_to_left(Align::Center)),
                |ui| {
                    window::buttons(ui);
                    menu::divider(ui, bar, ui.cursor().right() - space::S4);
                    ui.add_space(space::S12);
                    ui.spacing_mut().item_spacing.x = space::S8;
                    self.export_button(ui);
                    ui.cursor().right()
                },
            )
            .inner;
        let pad = space::S12;
        let dirty = self.history.is_dirty();
        let dirty_width = if dirty { space::S12 } else { 0.0 };
        let title_left = left + pad;
        let title_right = right - pad - dirty_width;
        let max_width = title_right - title_left;
        if max_width < j_ui::tokens::size::CONTROL {
            window::drag_area(ui, "app_bar_drag", bar.with_min_x(left).with_max_x(right));
            return;
        }

        let name = self.name();
        let galley = j_ui::widgets::fit_text(
            ui,
            &name,
            theme::body_strong(),
            color::ink(),
            (max_width - 2.0 * space::S8).min(320.0),
        );
        let height = j_ui::tokens::size::CONTROL;
        let width = (galley.size().x + 2.0 * space::S8).clamp(height, max_width);
        let x = (bar.center().x - width / 2.0)
            .min(title_right - width)
            .max(title_left);
        let rect = egui::Rect::from_min_size(
            egui::pos2(x, bar.center().y - height / 2.0),
            vec2(width, height),
        );
        window::drag_area(
            ui,
            "project_left_drag",
            bar.with_min_x(left).with_max_x(rect.left()),
        );
        window::drag_area(
            ui,
            "project_right_drag",
            bar.with_min_x(rect.right() + dirty_width).with_max_x(right),
        );
        let button = ui.put(rect, Button::icon("", &name).width(width));
        let button = if galley.elided {
            button.on_hover_text(&name)
        } else {
            button.on_hover_text(tr!("menu.project_tooltip"))
        };
        ui.painter()
            .galley(rect.center() - galley.size() / 2.0, galley, color::ink());
        self.project_menu(ui, &button);
        if dirty {
            ui.painter().circle_filled(
                rect.right_center() + vec2(space::S4, 0.0),
                2.0,
                color::ink_2(),
            );
        }
    }

    fn project_menu(&mut self, ui: &Ui, button: &egui::Response) {
        let mut action = None;
        menu::popup(button, ui.max_rect().bottom()).show(|ui| {
            for (a, label) in [
                (FileAction::New, tr!("menu.new_project")),
                (FileAction::Open, tr!("menu.open")),
                (FileAction::Save, tr!("menu.save")),
                (FileAction::SaveAs, tr!("menu.save_as")),
                (FileAction::Settings, tr!("menu.project_settings")),
                (FileAction::Shortcuts, tr!("menu.shortcuts")),
            ] {
                if ui.button(label).clicked() {
                    action = Some(a);
                }
            }
        });
        if let Some(action) = action {
            self.file_action(action);
            ui.ctx().request_repaint();
        }
    }

    /// The File menu, its left edge at `left`: each row runs its keymap action.
    /// Returns its right edge.
    fn file_menu(&mut self, ui: &mut Ui, left: f32) -> f32 {
        let button = menu_button(ui, tr!("menu.file"), left);
        let mut picked = None;
        let mut recent = None;
        let mut reframe = None;
        menu::popup(&button, ui.max_rect().bottom()).show(|ui| {
            for &id in menus::FILE {
                match id {
                    "" => {
                        ui.separator();
                    }
                    "recent" => {
                        ui.add_enabled_ui(!self.welcome.recent.is_empty(), |ui| {
                            menu::submenu(ui, tr!("menu.open_recent"), |ui| {
                                for r in &self.welcome.recent {
                                    let name = r.path.file_stem().unwrap_or_default();
                                    let b = ui.button(name.to_string_lossy());
                                    if b.on_hover_text(r.path.display().to_string()).clicked() {
                                        recent = Some(r.path.clone());
                                    }
                                }
                            });
                        });
                    }
                    "reframe" => {
                        menu::submenu(ui, tr!("menu.reframe"), |ui| {
                            for (label, aspect) in REFRAME {
                                if ui.button(label).clicked() {
                                    reframe = Some(aspect);
                                }
                            }
                        });
                    }
                    _ => {
                        if self.action_menu_item(ui, id) {
                            picked = Some(id);
                        }
                    }
                }
            }
        });
        if let Some(path) = recent {
            self.discard_then(Then::Recent(path));
        }
        if let Some(aspect) = reframe {
            self.reframe(aspect);
        }
        if let Some(id) = picked {
            self.run_action(id, true);
        }
        button.rect.right()
    }

    /// The Edit menu, its left edge at `left`: each row runs its keymap action, then Preferences.
    /// Returns its right edge.
    fn edit_menu(&mut self, ui: &mut Ui, left: f32) -> f32 {
        let previous_focus = ui.ctx().memory(|m| m.focused());
        let button = menu_button(ui, tr!("menu.edit"), left);
        if button.clicked() {
            self.command_palette.remember_menu_focus(previous_focus);
        }
        tutorial::anchor(ui.ctx(), "menu.edit", button.rect);
        let mut picked = None;
        menu::popup(&button, ui.max_rect().bottom()).show(|ui| {
            if self.action_menu_item(ui, "command_palette") {
                picked = Some("command_palette");
            }
            ui.separator();
            for &id in menus::EDIT {
                match id {
                    "" => {
                        ui.separator();
                    }
                    "clip_settings" => {
                        menu::submenu(ui, tr!("menu.clip_settings"), |ui| {
                            self.menu_actions(ui, menus::CLIP_SETTINGS, &mut picked);
                        });
                    }
                    "trimming" => {
                        menu::submenu(ui, tr!("menu.trimming"), |ui| {
                            self.menu_actions(ui, menus::TRIMMING, &mut picked);
                        });
                    }
                    "marks" => {
                        menu::submenu(ui, tr!("menu.marks"), |ui| {
                            self.menu_actions(ui, menus::MARKS, &mut picked);
                        });
                    }
                    "annotations" => {
                        menu::submenu(ui, tr!("menu.annotations"), |ui| {
                            self.menu_actions(ui, menus::ANNOTATIONS, &mut picked);
                        });
                    }
                    _ => {
                        if self.action_menu_item(ui, id) {
                            picked = Some(id);
                        }
                    }
                };
            }
            ui.separator();
            menu::submenu(ui, tr!("workspace.menu"), |ui| self.workspaces_menu(ui));
            if ui.button(tr!("menu.preferences")).clicked() {
                self.preferences.open(
                    crate::devices::input().devices(),
                    crate::settings_file::themes_dir(),
                );
            }
        });
        if let Some(id) = picked {
            self.run_action(id, true);
        }
        button.rect.right()
    }

    fn menu_actions(
        &mut self,
        ui: &mut Ui,
        actions: &[&'static str],
        picked: &mut Option<&'static str>,
    ) {
        for &action in actions {
            if self.action_menu_item(ui, action) {
                *picked = Some(action);
            }
        }
    }

    fn workspaces_menu(&mut self, ui: &mut Ui) {
        for id in [
            "workspace_editing",
            "workspace_captions",
            "workspace_audio",
            "workspace_save",
            "maximize_panel",
            "reset_layout",
        ] {
            if self.action_menu_item(ui, id) {
                self.run_action(id, true);
            }
        }
        ui.separator();
        let mut apply = None;
        let mut rename = None;
        let mut delete = None;
        for (index, personal) in self.workspaces.personal.iter().enumerate() {
            menu::submenu(ui, &personal.name, |ui| {
                if ui.button(tr!("workspace.apply")).clicked() {
                    apply = Some(index);
                    ui.close();
                }
                if ui.button(tr!("workspace.rename")).clicked() {
                    rename = Some(index);
                    ui.close();
                }
                if ui.button(tr!("workspace.delete")).clicked() {
                    delete = Some(index);
                    ui.close();
                }
            });
        }
        if let Some(index) = apply {
            let layout = self.workspaces.personal[index]
                .layout
                .restore(Panels::default());
            self.workspaces.apply(&mut self.dock, layout);
            self.layout_changed();
        }
        if let Some(index) = rename {
            self.workspaces.open_rename(index);
        }
        if let Some(index) = delete {
            self.workspaces.delete(index);
        }
    }

    fn apply_workspace(&mut self, builtin: Builtin) {
        self.workspaces
            .apply(&mut self.dock, builtin.layout(Panels::default()));
        self.layout_changed();
    }

    fn layout_changed(&mut self) {
        self.reveal_panel = None;
        if let Some(ctx) = &self.editor_context {
            ctx.memory_mut(|m| {
                if let Some(id) = m.focused() {
                    m.surrender_focus(id);
                }
            });
            ctx.request_repaint();
        }
    }

    /// The Timeline menu, its left edge at `left`. Returns its right edge.
    fn timeline_menu(&mut self, ui: &mut Ui, left: f32) -> f32 {
        let button = menu_button(ui, tr!("menu.timeline"), left);
        tutorial::anchor(ui.ctx(), "menu.timeline", button.rect);
        let (mut picked, mut transcript, mut export, mut captions) = (false, false, false, false);
        menu::popup(&button, ui.max_rect().bottom()).show(|ui| {
            picked = self.action_menu_item(ui, "generate_subtitles");
            export = self.action_menu_item(ui, "export_subtitles");
            transcript = ui.button(tr!("menu.transcript")).clicked();
            if self.action_menu_item(ui, "review_highlights") {
                self.run_action("review_highlights", true);
            }
            captions = self.action_menu_item(ui, "show_captions");
        });
        if picked {
            self.run_action("generate_subtitles", true);
        }
        if export {
            self.run_action("export_subtitles", true);
        }
        if transcript {
            self.show_panel(Tab::Transcript);
        }
        if captions {
            self.run_action("show_captions", true);
        }
        button.rect.right()
    }

    fn can_generate_subtitles(&self) -> bool {
        let selected = self.timeline.selected();
        crate::subtitles::Subtitles::can_open(self.history.project(), selected)
    }

    /// App menus and dispatch share the same availability and translated explanation.
    fn action_menu_item(&mut self, ui: &mut Ui, id: &str) -> bool {
        let available = self.action_applicability(id, true);
        let (name, shortcut) = self.keymap.label(id);
        let ink = if available.is_enabled() {
            color::ink()
        } else {
            color::ink_4()
        };
        let mut button = egui::Button::new(egui::RichText::new(name).color(ink));
        if !shortcut.is_empty() {
            button = button.shortcut_text(shortcut);
        }
        let response = ui.add_enabled(available.is_enabled(), button);
        #[cfg(all(debug_assertions, feature = "debug-ui"))]
        j_ui_debug::target(ui, &response, &format!("jvid/actions/{id}"), name);
        let response = if let Some(reason) = available.reason() {
            response.on_disabled_hover_text(reason)
        } else {
            response
        };
        if id == "generate_subtitles" {
            tutorial::anchor(ui.ctx(), "menu.generate_subtitles", response.rect);
        }
        response.clicked()
    }

    fn show_command_palette(&mut self, ui: &mut Ui) {
        if !self.command_palette.needs_frame() {
            return;
        }
        let mut palette = std::mem::take(&mut self.command_palette);
        let map = self.keymap.clone();
        let picked = palette.show(ui, &map, |id| self.action_applicability(id, false));
        self.command_palette = palette;
        if let Some(id) = picked {
            self.run_action(id, false);
        }
    }

    /// The Help menu, its left edge at `left`.
    fn help_menu(&mut self, ui: &mut Ui, left: f32) -> f32 {
        let button = menu_button(ui, tr!("menu.help"), left);
        menu::popup(&button, ui.max_rect().bottom()).show(|ui| {
            self.tutorials_menu(ui);
            if ui.button(tr!("components.title")).clicked() {
                self.components.open = true;
            }
            if ui.button(tr!("updates.check")).clicked() {
                self.updates.check(true);
            }
            if ui.button(tr!("menu.about")).clicked() {
                self.prompts.push(Prompt::About);
            }
        });
        button.rect.right()
    }

    fn file_action(&mut self, action: FileAction) {
        match action {
            FileAction::New => self.discard_then(Then::New),
            // In a lesson the dialog comes first, so cancelling it leaves the lesson running.
            FileAction::Open if self.lesson.is_some() => {
                if let Some(path) = project_dialog().pick_file() {
                    self.discard_then(Then::Recent(path));
                }
            }
            FileAction::Open => self.discard_then(Then::Open),
            FileAction::Save => {
                self.save(false);
            }
            FileAction::SaveAs => {
                self.save(true);
            }
            FileAction::Collect => self
                .collection
                .open(self.history.project(), self.path.as_deref()),
            FileAction::Settings => self.settings_dialog.open(self.history.project()),
            FileAction::Shortcuts => self.keymap_editor.open(),
        }
    }

    /// Saves to the current path, asking for one first if there is none or `as_new`.
    /// Returns false if cancelled or the save failed.
    fn save(&mut self, as_new: bool) -> bool {
        if !self.finalize_take() {
            return false;
        }
        let path = match (&self.path, as_new) {
            (Some(p), false) => p.clone(),
            _ => {
                let Some(mut p) = project_dialog()
                    .set_file_name(format!("{}.jvid", self.name()))
                    .save_file()
                else {
                    return false;
                };
                if p.extension().is_none_or(|e| e != "jvid") {
                    p.as_mut_os_string().push(".jvid");
                }
                p
            }
        };
        self.save_to(path)
    }

    /// Saves a copy reframed to `aspect` (width:height) under a new name and opens it, leaving
    /// this project as it is.
    fn reframe(&mut self, aspect: [u32; 2]) {
        let [aw, ah] = aspect;
        let Some(mut path) = project_dialog()
            .set_file_name(format!("{}-{aw}x{ah}.jvid", self.name()))
            .save_file()
        else {
            return;
        };
        if path.extension().is_none_or(|e| e != "jvid") {
            path.as_mut_os_string().push(".jvid");
        }
        let project = self.history.project();
        let st = project.settings();
        let (w, h) = jvid_core::reframe::frame_size(st.width, st.height, aspect);
        let copy = project.reframed(w, h, jvid_render::text::drawn_bounds);
        match project_file::save(&copy, &path) {
            Ok(()) => self.discard_then(Then::Recent(path)),
            Err(e) => self.error(tr!("app.save_failed", path = path.display(), error = e)),
        }
    }

    /// Saves the project to `path`, which becomes its path. Returns false if the save failed.
    fn save_to(&mut self, path: PathBuf) -> bool {
        if !self.finalize_take() {
            return false;
        }
        match project_file::save(self.history.project(), &path) {
            Ok(()) => {
                self.history.mark_saved();
                // A lesson's sandbox is untitled too, but the untitled autosave is the user's.
                if self.path.is_none()
                    && self.lesson.is_none()
                    && let Some(p) = &self.untitled
                {
                    autosave::clear(p);
                }
                welcome::remember(
                    &mut self.welcome.recent,
                    Recent::of(&path, self.history.project()),
                );
                self.path = Some(path);
                true
            }
            Err(e) => {
                self.error(tr!("app.save_failed", path = path.display(), error = e));
                false
            }
        }
    }

    /// Opens the export dialog; while jobs exist it shows progress and a chevron opens the queue
    /// menu. After a failure the chevron is a Red alert until the menu opens, since the toast may
    /// have gone unseen during a long render.
    fn export_button(&mut self, ui: &mut Ui) {
        if !self.queue.is_empty() {
            let button = if self.queue.failed_unseen {
                Button::icon(icon::CIRCLE_ALERT, tr!("export.queue")).ink(color::red())
            } else {
                Button::icon(icon::CHEVRON_DOWN, tr!("export.queue"))
            };
            let r = ui
                .add(button)
                .on_hover_text(trn!("export.queue_pending", self.queue.pending()));
            let shortcut = self.keymap.shortcut("export");
            let mut action = None;
            menu::popup(&r, ui.max_rect().bottom())
                .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
                .show(|ui| action = self.queue.menu(ui, &shortcut));
            self.queue_action(ui.ctx(), action);
        }
        if self.queue.pending() > 0 {
            ui.ctx().request_repaint();
        }
        let label = match self.queue.running() {
            Some(p) => tr!("export.progress", percent = format!("{:.0}", p * 100.0)),
            None => tr!("export.export").into(),
        };
        let state = if self.can_export() {
            State::Live
        } else {
            State::Disabled
        };
        // While a queue exists, "Exporting 9%" to "Export" keeps the chevron still.
        let min = if self.queue.is_empty() { 0.0 } else { 112.0 };
        let export = ui
            .add(Button::primary(&label).state(state).width(min))
            .on_disabled_hover_text(tr!("export.nothing"));
        tutorial::anchor(ui.ctx(), "export", export.rect);
        if export.clicked() {
            self.run_action("export", true);
        }
    }

    /// What the Export menu or the Render Queue panel asked the app for.
    fn queue_action(&mut self, ctx: &egui::Context, action: Option<QueueAction>) {
        match action {
            Some(QueueAction::New) if self.can_export() => {
                egui::Popup::close_all(ctx);
                self.run_action("export", true);
            }
            Some(QueueAction::Show) => {
                egui::Popup::close_all(ctx);
                self.show_queue();
            }
            Some(QueueAction::Close) => self.close_panel(Tab::RenderQueue),
            _ => {}
        }
    }

    /// Focuses the Render Queue panel, first splitting it off the right of Timeline if closed.
    pub fn show_queue(&mut self) {
        self.show_panel(Tab::RenderQueue);
    }

    /// Focuses a closable panel, first splitting it off the right of Timeline if closed.
    fn show_panel(&mut self, tab: Tab) {
        self.workspaces.restore_maximized(&mut self.dock);
        if self.dock.find_tab(&tab).is_none() {
            match self.dock.find_main_surface_tab(&Tab::Timeline) {
                Some((node, _)) => {
                    let tree = self.dock.main_surface_mut();
                    tree.split_right(node, 0.5, vec![tab]);
                }
                None => self.dock.push_to_first_leaf(tab),
            }
        }
        self.focus_panel(tab);
    }

    /// Activate as well as focus: a leaf may contain several tabs.
    fn focus_panel(&mut self, tab: Tab) {
        self.workspaces.restore_maximized(&mut self.dock);
        if let Some(path) = self.dock.find_tab(&tab) {
            let _ = self.dock.set_active_tab(path);
            self.dock.set_focused_node_and_surface(path.node_path());
            self.reveal_panel = Some(tab);
            if let Some(ctx) = &self.editor_context {
                ctx.memory_mut(|m| {
                    if let Some(id) = m.focused() {
                        m.surrender_focus(id);
                    }
                });
                ctx.request_repaint();
            }
        }
    }

    /// Restore panel placement, keeping optional panels open and their work intact.
    fn reset_layout(&mut self) {
        self.workspaces.reset(&mut self.dock, Panels::default());
        self.focus_panel(Tab::Timeline);
    }

    fn close_panel(&mut self, tab: Tab) {
        self.workspaces.restore_maximized(&mut self.dock);
        if let Some(path) = self.dock.find_tab(&tab) {
            self.dock.remove_tab(path);
        }
    }

    fn can_export(&self) -> bool {
        self.history.project().sequence().duration() > Time(0) && self.preview.gpu().is_some()
    }

    /// Queues `req` on a snapshot of the project, so later edits don't change the file.
    fn queue_export(&mut self, req: Request, gpu: (wgpu::Device, wgpu::Queue), now: f64) {
        if self.queue.writing(&req.path)
            || (req.sidecar && self.queue.writing(&req.path.with_extension("srt")))
        {
            let msg = tr!("export.busy", path = req.path.display());
            self.toasts.push((msg, now + TOAST_SECS));
            return;
        }
        let project = self.history.project().clone();
        let path = req.path.clone();
        let preset = match req.lossless {
            Some(crate::export::Lossless::Copy) => tr!("export.copy").to_owned(),
            Some(crate::export::Lossless::Smart) => tr!("export.smart").to_owned(),
            None => crate::export::shown_name(&self.export_dialog.presets, &req.preset).into(),
        };
        let duration = req.range.1 - req.range.0;
        let sidecar = req.sidecar;
        let job = crate::export::submit(&self.exports, project, req, gpu);
        if self.queue.push(path.clone(), preset, duration, job) && sidecar {
            self.queue.reserve_sidecar(&path);
        }
    }

    /// Takes finished exports' results: each posts a notification, failures also a toast.
    fn poll_export(&mut self, now: f64) {
        for (path, r) in self.queue.poll() {
            let name = path.file_name().unwrap_or_default().to_string_lossy();
            match r {
                Ok(()) => crate::export::queue::notify(tr!("export.finished"), &name),
                Err(ExportError::Failed(e)) => {
                    crate::export::queue::notify(
                        tr!("export.failed_title"),
                        &tr!("export.failed_file", name = name, error = e),
                    );
                    self.toasts
                        .push((tr!("export.failed", error = e), now + TOAST_SECS));
                }
                Err(ExportError::Cancelled) => {}
            }
        }
    }

    /// Saves the visible transcript text without touching project state or rendering.
    fn export_transcript(&mut self, text: &str) {
        let Some(path) = FileDialog::new()
            .set_title(tr!("transcript.export_text"))
            .add_filter(tr!("transcript.text_filter"), &["txt"])
            .set_file_name(format!("{}-transcript.txt", self.name()))
            .save_file()
        else {
            return;
        };
        if let Err(error) = crate::transcript::text::export(
            &path,
            text,
            self.history.project(),
            self.path.as_deref(),
        ) {
            self.error(tr!(
                "app.export_failed",
                path = path.display(),
                error = error
            ));
        }
    }

    /// Saves the timeline playhead as a full-resolution Program PNG.
    fn export_frame(&mut self) {
        let Some(path) = FileDialog::new()
            .set_title(tr!("action.export_frame"))
            .add_filter(tr!("app.png_filter"), &["png"])
            .set_file_name(tr!("app.frame_file"))
            .save_file()
        else {
            return;
        };
        if let Err(e) =
            self.preview
                .export_frame(self.history.project(), self.timeline.playhead(), &path)
        {
            self.error(tr!("app.export_failed", path = path.display(), error = e));
        }
    }

    /// `,` / `.`: the Source viewer's in/out at the playhead on the targeted tracks, then the
    /// playhead moves to the end of the new clip, as in Premiere.
    fn place_from_source(&mut self, insert: bool) {
        let Some(asset) = self.preview.source_asset() else {
            return;
        };
        let at = self.timeline.playhead();
        let Some(p) = self
            .history
            .project()
            .placement(asset, at, insert, None, false)
        else {
            return;
        };
        let end = p.start + (p.source_out - p.source_in);
        match self.history.apply(Command::Place(p)) {
            Ok(_) => self.timeline.seek(end),
            Err(e) => tracing::warn!("place failed: {e}"),
        }
    }

    /// App dialogs own keyboard input from opening through dismissal, including their
    /// first frame before egui has registered a modal layer. Nested widget modals use
    /// egui's shared ownership state instead of another app-specific list.
    fn modal_owns_input(&self, ctx: &egui::Context) -> bool {
        self.collection.is_open()
            || self.speech_review.is_some()
            || self.settings_dialog.draft.is_some()
            || self.export_dialog.is_open()
            || self.versions_dialog.is_open()
            || self.subtitle_export.is_open()
            || self.preferences.is_open()
            || self.components.open
            || self.updates.open
            || self.keymap_editor.is_open()
            || self.command_palette.is_open()
            || self.workspaces.is_open()
            || self.subtitles.is_open()
            || !self.prompts.is_empty()
            || self.bin.confirm_remove.is_some()
            || self.bin.library_modal_open()
            || ctx.memory(|m| m.top_modal_layer().is_some())
    }

    /// P1 adapter for the shared A1 availability gate. Inspector, menus and dispatch all
    /// delegate their actual target/resource checks to the same transfer clipboard.
    fn settings_transfer_applicability(
        &mut self,
        id: &str,
        menu: bool,
    ) -> Option<keymap::Applicability> {
        if !matches!(id, "copy_settings" | "paste_settings" | "personal_presets") {
            return None;
        }
        let focused = self.dock.find_active_focused().map(|(_, tab)| *tab);
        let eligible = matches!(focused, Some(Tab::Timeline | Tab::Inspector))
            || (focused == Some(Tab::Preview) && self.preview_active == 1);
        if !menu && !eligible {
            return Some(keymap::Applicability::Disabled(
                "settings_transfer.focus_clip",
            ));
        }
        let Some(ctx) = self.editor_context.as_ref() else {
            return Some(keymap::Applicability::Disabled(
                "settings_transfer.invalid_target",
            ));
        };
        let selected: Vec<_> = self.timeline.selected().iter().copied().collect();
        if id == crate::personal_presets::ACTION {
            return Some(crate::personal_presets::open_applicability(
                ctx,
                self.history.project(),
                &selected,
            ));
        }
        Some(crate::settings_transfer::with(ctx, |transfer| match id {
            "copy_settings" => crate::settings_transfer::Transfer::copy_applicability(
                self.history.project(),
                &selected,
            ),
            _ => transfer.applicability(self.history.project(), &selected),
        }))
    }

    /// One availability result for the same target the executor will use. Menus explicitly
    /// target Timeline; shortcuts and the palette preserve the focused dock and monitor.
    fn action_applicability(&mut self, id: &str, menu: bool) -> Applicability {
        if let Some(result) = self.speech_review_applicability(id) {
            return result;
        }
        if crate::annotations::kind(id).is_some() {
            return self.annotation_applicability(menu);
        }
        if crate::media_bin::library::ACTIONS.contains(&id) {
            return self.media_library_applicability(id);
        }
        if let Some(applicable) = self.settings_transfer_applicability(id, menu) {
            return applicable;
        }
        let Some(action) = keymap::ACTIONS.iter().find(|a| a.id == id) else {
            return Applicability::Disabled("palette.unavailable");
        };
        let enabled = match id {
            "review_highlights" => Some(!self.on_welcome),
            "export_versions" => return Applicability::when(self.can_export(), "export.nothing"),
            "export_highlights" | "export_highlight_versions" => {
                let revision = crate::highlight_review::ReviewRevision::current(
                    self.project_session,
                    &self.history,
                );
                self.highlight_review
                    .sync(revision, self.history.project().sequence());
                if self.highlight_review.is_stale(revision) {
                    return Applicability::Disabled("highlights.stale");
                }
                if self.highlight_review.selected().is_empty() {
                    return Applicability::Disabled("highlights.no_selected");
                }
                if self
                    .highlight_review
                    .snapshot(self.project_session, &self.history)
                    .is_err()
                {
                    return Applicability::Disabled("highlights.invalid_span");
                }
                return Applicability::when(self.can_export(), "export.nothing");
            }
            "maximize_panel" => {
                return Applicability::when(
                    !self.on_welcome
                        && (self.workspaces.is_maximized()
                            || self.dock.find_active_focused().is_some()),
                    "workspace.focus_panel",
                );
            }
            "workspace_editing" | "workspace_captions" | "workspace_audio" | "workspace_save"
            | "reset_layout" | "show_captions" => Some(!self.on_welcome),
            "export_frame" => {
                return Applicability::when(
                    self.history.project().sequence().duration() > Time(0),
                    "preview.no_frame",
                );
            }
            "undo" => Some(self.history.can_undo()),
            "redo" | "redo_alt" => Some(self.history.can_redo()),
            "export" => return Applicability::when(self.can_export(), "export.nothing"),
            "generate_subtitles" => Some(self.can_generate_subtitles()),
            "insert" | "overwrite" => {
                return Applicability::when(
                    self.preview.source_asset().is_some(),
                    "palette.no_source",
                );
            }
            "new_project" | "open_project" | "save" | "save_as" | "collect_project" | "import"
            | "import_subtitles" | "export_subtitles" | "quit" | "record" | "command_palette"
            | "focus_media" | "focus_effects" | "focus_source" | "focus_program"
            | "focus_timeline" | "focus_inspector" => Some(true),
            _ => None,
        };
        if let Some(enabled) = enabled {
            return Applicability::when(enabled, "palette.unavailable");
        }
        // Stopping a take always works, even after moving focus to another panel.
        if self.take.is_some() && matches!(id, "play_stop" | "shuttle_stop") {
            return Applicability::Enabled;
        }
        let focused = self.dock.find_active_focused().map(|(_, t)| *t);
        let preview = !menu && focused == Some(Tab::Preview);
        if preview && self.preview_active == 0 && SOURCE_ACTIONS.contains(&id) {
            return Applicability::when(self.preview.source_asset().is_some(), "palette.no_source");
        }
        let program = preview && self.preview_active == 1;
        let timeline = focused == Some(Tab::Timeline);
        if (timeline || program || menu) && PROGRAM_ACTIONS.contains(&id) {
            return Applicability::Enabled;
        }
        let marking = program && MARK_ACTIONS.contains(&id);
        let tool = matches!(id, "selection_tool" | "razor_tool" | "text_tool");
        if timeline || menu || marking || (program && tool) {
            return Applicability::when(
                self.timeline.can(id, self.history.project().sequence()),
                "palette.unavailable",
            );
        }
        let reason = if action.context == keymap::Context::Global
            && SOURCE_ACTIONS.contains(&id)
            && PROGRAM_ACTIONS.contains(&id)
        {
            "palette.focus_playback"
        } else {
            "palette.focus_timeline"
        };
        Applicability::Disabled(reason)
    }

    /// The media library uses the same target and reason for menu, palette and dispatch.
    fn media_library_applicability(&mut self, id: &str) -> keymap::Applicability {
        let focused = self
            .dock
            .find_active_focused()
            .is_some_and(|(_, tab)| *tab == Tab::Media);
        self.bin
            .library_applicability(id, self.history.project(), focused)
    }

    /// Availability for annotation creation in Program.
    fn annotation_applicability(&mut self, menu: bool) -> crate::keymap::Applicability {
        let focused = self.dock.find_active_focused().map(|(_, tab)| *tab);
        crate::keymap::Applicability::when(
            !self.on_welcome
                && (menu
                    || focused == Some(Tab::Timeline)
                    || (focused == Some(Tab::Preview) && self.preview_active == 1)),
            "annotations.program_only",
        )
    }

    /// Coordinator's shared action applicability adapter consumes this same result.
    pub(crate) fn speech_review_applicability(&self, id: &str) -> Option<keymap::Applicability> {
        (id == "review_speech_cuts").then(|| {
            if self.take.is_some() {
                keymap::Applicability::Disabled("timeline.stop_recording")
            } else {
                crate::speech_review::applicability(
                    self.history.project(),
                    self.timeline.selected(),
                )
            }
        })
    }

    /// Runs a keymap action; `menu` (Edit menu or app bar) targets the timeline whatever has
    /// focus. shortcut: unimplemented actions are stubs until their features land.
    fn run_action(&mut self, id: &str, menu: bool) {
        if !self.action_applicability(id, menu).is_enabled() {
            return;
        }
        if crate::media_bin::library::ACTIONS.contains(&id) {
            if self.media_library_applicability(id).is_enabled()
                && let Some(command) = self.bin.library_action(id, self.history.project())
                && let Err(error) = self.history.apply(command)
            {
                tracing::warn!("library edit failed: {error}");
            }
            return;
        }
        // Space and K stop the take along with playback, wherever focus is.
        if self.take.is_some() && matches!(id, "play_stop" | "shuttle_stop" | "record") {
            self.end_take();
            return;
        }
        if self.take.is_some()
            && matches!(
                id,
                "go_to_start"
                    | "go_to_end"
                    | "step_back"
                    | "step_forward"
                    | "step_back_second"
                    | "step_forward_second"
                    | "prev_edit"
                    | "next_edit"
                    | "prev_edit_alt"
                    | "next_edit_alt"
                    | "clip_start"
                    | "clip_end"
                    | "go_to_in"
                    | "go_to_out"
                    | "next_marker"
                    | "prev_marker"
            )
            && !self.finalize_take()
        {
            return;
        }
        match id {
            "personal_presets" => {
                if !self
                    .settings_transfer_applicability(id, menu)
                    .is_some_and(keymap::Applicability::is_enabled)
                {
                    return;
                }
                let Some(ctx) = self.editor_context.clone() else {
                    return;
                };
                let selected: Vec<_> = self.timeline.selected().iter().copied().collect();
                if let Some(category) = crate::personal_presets::target_category(
                    &ctx,
                    self.history.project(),
                    &selected,
                ) {
                    crate::personal_presets::reveal(&ctx, category);
                    self.focus_panel(Tab::Inspector);
                }
                return;
            }
            "copy_settings" | "paste_settings" => {
                if !self
                    .settings_transfer_applicability(id, menu)
                    .unwrap()
                    .is_enabled()
                {
                    return;
                }
                let ctx = self.editor_context.clone().unwrap();
                let selected: Vec<_> = self.timeline.selected().iter().copied().collect();
                let result = crate::settings_transfer::with(&ctx, |transfer| {
                    if id == "copy_settings" {
                        transfer
                            .copy(self.history.project(), &selected, self.timeline.playhead())
                            .map(|_| None)
                    } else {
                        transfer
                            .command(self.history.project(), &selected)
                            .map(Some)
                    }
                });
                match result {
                    Ok(Some(command)) => {
                        if let Err(error) = self.history.apply(command) {
                            tracing::warn!("paste settings: {error}");
                        }
                    }
                    Err(error) => tracing::warn!("transfer settings: {error}"),
                    Ok(None) => {}
                }
                return;
            }
            "export_versions" | "export_highlight_versions" => {
                let source = if id == "export_highlight_versions" {
                    self.highlight_review
                        .snapshot(self.project_session, &self.history)
                        .map_err(|_| tr!("highlights.stale").to_owned())
                        .and_then(|selection| {
                            crate::export::versions::VersionSource::highlights(
                                self.project_session,
                                &self.history,
                                &selection,
                            )
                        })
                } else {
                    self.export_dialog
                        .version_source(self.project_session, &self.history)
                };
                match source {
                    Ok(source) => self.versions_dialog.open(source, &self.name()),
                    Err(error) => self.error(error),
                }
                return;
            }
            "review_highlights" => return self.show_panel(Tab::Highlights),
            "export_highlights" => {
                if let Ok(selection) = self
                    .highlight_review
                    .snapshot(self.project_session, &self.history)
                    && selection
                        .validate(self.project_session, &self.history)
                        .is_ok()
                {
                    let _ = self.export_dialog.open_highlight_selection(
                        &selection,
                        self.project_session,
                        &self.history,
                        &self.name(),
                    );
                }
                return;
            }
            "show_captions" => {
                self.show_panel(Tab::Captions);
                return;
            }
            "workspace_editing" => return self.apply_workspace(Builtin::Editing),
            "workspace_captions" => return self.apply_workspace(Builtin::Captions),
            "workspace_audio" => return self.apply_workspace(Builtin::Audio),
            "workspace_save" => return self.workspaces.open_save(),
            "reset_layout" => return self.reset_layout(),
            "maximize_panel" => {
                self.workspaces.toggle_maximize(&mut self.dock);
                self.layout_changed();
                return;
            }
            "command_palette" => {
                if let Some(ctx) = &self.editor_context {
                    if menu {
                        self.command_palette.open_from_menu(ctx);
                    } else {
                        self.command_palette.open(ctx);
                    }
                }
                return;
            }
            "quit" => {
                if let Some(ctx) = &self.editor_context {
                    ctx.send_viewport_cmd(ViewportCommand::Close);
                }
                return;
            }
            "review_speech_cuts" => {
                if self.speech_review_applicability(id).unwrap().is_enabled() {
                    if self.preview.playing() {
                        self.preview.program_action("shuttle_stop");
                    }
                    self.preview
                        .source_action("shuttle_stop", self.history.project());
                    let revision = crate::speech_review::Revision {
                        session: self.project_session,
                        history: self.history.rev(),
                        transcript: self.transcript.review_revision(),
                    };
                    self.speech_review = Some(crate::speech_review::Review::open(
                        self.history.project(),
                        revision,
                        self.timeline.selected(),
                    ));
                }
                return;
            }
            "record" => return self.start_take(),
            "undo" => {
                self.history.undo();
                return;
            }
            "redo" | "redo_alt" => {
                self.history.redo();
                return;
            }
            "new_project" => return self.file_action(FileAction::New),
            "open_project" => return self.file_action(FileAction::Open),
            "save" => return self.file_action(FileAction::Save),
            "save_as" => return self.file_action(FileAction::SaveAs),
            "collect_project" => return self.file_action(FileAction::Collect),
            "import" => return self.import_dialog(),
            "import_subtitles" => return self.import_subtitles(),
            "export_subtitles" => {
                self.subtitle_export.open(&self.name());
                return;
            }
            "generate_subtitles" => {
                if self.can_generate_subtitles() {
                    self.subtitles.open();
                }
                return;
            }
            "export" => {
                if self.can_export() {
                    let seq = self.history.project().sequence();
                    self.export_dialog.open(seq, &self.name());
                }
                return;
            }
            _ => {}
        }
        let preview_focused = !menu
            && self
                .dock
                .find_active_focused()
                .is_some_and(|(_, t)| *t == Tab::Preview);
        if preview_focused
            && self.preview_active == 0
            && self.preview.source_asset().is_some()
            && SOURCE_ACTIONS.contains(&id)
        {
            let project = self.history.project();
            if let Some(c) = self.preview.source_action(id, project)
                && let Err(e) = self.history.apply(c)
            {
                tracing::warn!("source mark failed: {e}");
            }
            return;
        }
        let timeline_focused = self
            .dock
            .find_active_focused()
            .is_some_and(|(_, t)| *t == Tab::Timeline);
        let program_focused = preview_focused && self.preview_active == 1;
        if let Some(kind) = crate::annotations::kind(id) {
            if self.annotation_applicability(menu).is_enabled() {
                match crate::annotations::create(&mut self.history, kind, self.timeline.playhead())
                {
                    Ok(clip) => {
                        self.preview_active = 1;
                        self.timeline
                            .action("selection_tool", self.history.project());
                        self.timeline.select_program_clip(clip);
                    }
                    Err(e) => tracing::warn!("annotation creation failed: {e}"),
                }
            }
            return;
        }
        if (timeline_focused || program_focused || menu) && PROGRAM_ACTIONS.contains(&id) {
            self.preview_active = 1;
            self.preview.program_action(id);
            return;
        }
        let marking = program_focused && MARK_ACTIONS.contains(&id);
        let tool = matches!(id, "selection_tool" | "razor_tool" | "text_tool");
        if (timeline_focused || menu || marking || (program_focused && tool))
            && self.timeline.action(id, self.history.project())
        {
            return;
        }
        let tab = match id {
            "focus_media" => Tab::Media,
            "focus_effects" => {
                self.bin.tab = 1;
                Tab::Media
            }
            "focus_timeline" => Tab::Timeline,
            "focus_inspector" => Tab::Inspector,
            "focus_source" => {
                self.preview_active = 0;
                Tab::Preview
            }
            "focus_program" => {
                self.preview_active = 1;
                Tab::Preview
            }
            "export_frame" => return self.export_frame(),
            "insert" | "overwrite" => return self.place_from_source(id == "insert"),
            _ => {
                tracing::debug!("action {id} has no implementation yet");
                return;
            }
        };
        self.focus_panel(tab);
    }

    /// Starts a voiceover take on the armed track at the playhead, and plays the timeline
    /// under it. With no audio track armed, records into a new one, armed. Errors leave the
    /// project unchanged.
    fn start_take(&mut self) {
        let Some(dir) = crate::record::media_dir(self.path.as_deref()) else {
            return;
        };
        let seq = self.history.project().sequence();
        let armed = self.timeline.armed.and_then(|id| seq.track(id));
        let armed = armed.filter(|t| t.kind == TrackKind::Audio).map(|t| t.id);
        // Track creation is a short transaction, rolled back if the device will not open.
        let txn = self.history.begin();
        let track = match armed {
            Some(id) => Ok(id),
            None => self
                .history
                .apply(Command::AddTrack {
                    kind: TrackKind::Audio,
                    name: String::new(),
                })
                .map_err(|e| e.to_string())
                .and_then(|c| match c {
                    jvid_core::history::Created::Track(id) => Ok(id),
                    _ => Err(tr!("timeline.record_no_track").into()),
                }),
        };
        let device = Some(self.input_device.as_str()).filter(|d| !d.is_empty());
        let input = self.input.get_or_insert_with(crate::devices::input);
        let start = self.timeline.playhead();
        let take = track.and_then(|track| {
            crate::record::Take::start(input.as_mut(), device, &dir, track, start)
        });
        match take {
            Ok(take) => {
                if txn {
                    self.history.commit();
                }
                self.timeline.armed = Some(take.track);
                self.take = Some(take);
                self.on_welcome = false;
                self.preview_active = 1;
                self.preview.record(start);
            }
            Err(e) => {
                if txn {
                    self.history.rollback();
                }
                self.timeline.notice = Some(tr!("timeline.record_failed", error = e));
            }
        }
    }

    /// Stops recording from a transport or tutorial action.
    fn end_take(&mut self) {
        self.finalize_take();
    }

    /// Finalizes before dirty checking or saving. Cancel keeps this completed, undoable edit;
    /// failure prevents navigation and leaves the WAV on disk for recovery.
    fn finalize_take(&mut self) -> bool {
        let Some(take) = self.take.take() else {
            return true;
        };
        self.timeline.level = None;
        self.timeline.live = None;
        self.preview.recording = None;
        self.preview.record_clicked = false;
        self.preview.program_action("shuttle_stop");
        let path = take.path.clone();
        let finished = take.finish(&mut self.history);
        match finished {
            Ok(Some(peaks)) => self.timeline.recorded(path, peaks),
            Ok(None) => {}
            Err(e) => {
                self.error(tr!("timeline.record_save_failed", error = e));
                return false;
            }
        }
        true
    }

    /// Runs the take a frame: feeds the header meter and the live clip, and ends it when the
    /// track is disarmed or the device fails.
    fn poll_take(&mut self, ctx: &egui::Context) {
        let Some(take) = &mut self.take else {
            return;
        };
        if self.timeline.armed != Some(take.track) || !self.preview.playing() {
            self.end_take();
            return;
        }
        match take.poll() {
            Ok(level) => {
                self.timeline.level = Some(level);
                take.show(&mut self.timeline.live);
                ctx.request_repaint();
            }
            Err(e) => {
                self.end_take();
                self.timeline.notice = Some(e);
            }
        }
    }

    /// Before the project is replaced: a take in progress lands in the old one.
    fn leave_project(&mut self) -> bool {
        if !self.finalize_take() {
            return false;
        }
        self.timeline.armed = None;
        true
    }

    /// Asks for media files and queues them for import.
    fn import_dialog(&mut self) {
        let mut dialog = FileDialog::new().set_title(tr!("app.import_title"));
        // A lesson's sample clips sit in the app data folder, where no one would look.
        if self.lesson.is_some() {
            match crate::samples::dir() {
                Ok(Some(dir)) => dialog = dialog.set_directory(dir),
                Ok(None) => {}
                Err(e) => tracing::warn!("couldn't write the sample clips: {e}"),
            }
        }
        if let Some(paths) = dialog.pick_files() {
            self.import(paths);
        }
    }

    /// Asks for an `.srt` and adds it as a subtitle track in the Caption style.
    fn import_subtitles(&mut self) {
        let Some(path) = FileDialog::new()
            .set_title(tr!("action.import_subtitles"))
            .add_filter(verbatim("SubRip"), &["srt"])
            .pick_file()
        else {
            return;
        };
        let cues = match std::fs::read(&path) {
            Ok(b) => jvid_core::srt::parse(&String::from_utf8_lossy(&b)),
            Err(e) => return tracing::warn!("couldn't read {}: {e}", path.display()),
        };
        let [.., (_, style)] = jvid_core::model::Text::presets();
        let name = tr!("app.subtitles").to_string();
        if let Err(e) = self
            .history
            .apply(Command::ImportSubtitles { name, cues, style })
        {
            tracing::warn!("subtitle import failed: {e}");
        }
    }

    fn import(&mut self, paths: impl IntoIterator<Item = PathBuf>) {
        let existing: Vec<_> = self
            .history
            .project()
            .assets()
            .iter()
            .map(|a| a.path.clone())
            .collect();
        self.importer.submit(paths, &existing);
    }

    /// Applies a finished batch and queues toasts for files that failed.
    fn poll_import(&mut self, now: f64) {
        let polled = self.importer.poll();
        if let Some(batch) = polled.batch {
            // Import never fails; duplicates are skipped inside the command.
            let fit = self
                .match_source
                .then(|| welcome::match_source(&batch))
                .flatten();
            let paths: Vec<_> = batch.iter().map(|(p, _)| p.clone()).collect();
            let _ = self.history.apply(Command::Import(batch));
            if let Some((width, height, frame_rate)) = fit {
                let settings = ProjectSettings {
                    width,
                    height,
                    frame_rate,
                    ..self.history.project().settings().clone()
                };
                let _ = self.history.apply(Command::SetSettings(settings));
                self.match_source = false;
            }
            if std::mem::take(&mut self.place_import) {
                self.place_imported(&paths);
            }
        }
        self.toasts
            .extend(polled.errors.into_iter().map(|e| (e, now + TOAST_SECS)));
        self.toasts.retain(|(_, until)| *until > now);
    }

    /// Places the imported `paths` end to end from the timeline's start.
    fn place_imported(&mut self, paths: &[PathBuf]) {
        let mut at = Time(0);
        for path in paths {
            let project = self.history.project();
            let Some(p) = project
                .assets()
                .iter()
                .find(|a| &a.path == path)
                .and_then(|a| project.placement(a.id, at, false, None, false))
            else {
                continue;
            };
            at = p.start + (p.source_out - p.source_in);
            if let Err(e) = self.history.apply(Command::Place(p)) {
                tracing::warn!("place failed: {e}");
            }
        }
    }

    /// Asks where an offline asset went, then relinks it and the others found beside it.
    fn relink_dialog(&mut self, id: AssetId) {
        let Some(asset) = self.history.project().asset(id) else {
            return;
        };
        let dialog =
            FileDialog::new().set_title(tr!("app.relink_title", name = asset.display_name()));
        let dialog = match asset.path.parent().filter(|d| d.is_dir()) {
            Some(d) => dialog.set_directory(d),
            None => dialog,
        };
        if let Some(chosen) = dialog.pick_file() {
            let cmd = relink::plan(self.history.project(), &self.missing, id, chosen);
            if let Err(e) = self.history.apply(cmd) {
                tracing::warn!("relink failed: {e}");
            }
        }
    }

    /// `None` in a lesson, so the sandbox never overwrites the untitled project's autosave.
    fn autosave_target(&self) -> Option<PathBuf> {
        if self.lesson.is_some() {
            return None;
        }
        self.path.clone().or_else(|| self.untitled.clone())
    }

    /// Runs `then` now if the project is clean, else once the user saves or discards it.
    fn discard_then(&mut self, then: Then) {
        // The question is about the user's project, not the lesson's.
        if !self.finalize_take() {
            return;
        }
        self.end_lesson();
        if self.history.is_dirty() {
            self.prompts.push(Prompt::Discard(then));
        } else {
            self.proceed(then);
        }
    }

    fn proceed(&mut self, then: Then) {
        match then {
            Then::New => {
                self.new_project(Some(ProjectSettings::default()));
                self.on_welcome = true;
            }
            Then::Open => {
                if let Some(path) = project_dialog().pick_file() {
                    self.open(path);
                }
            }
            Then::Recent(path) => self.open(path),
            Then::Close => self.closing = true,
        }
    }

    fn error(&mut self, message: String) {
        self.prompts.push(Prompt::Error(message));
    }

    fn update_work(&self) -> j_update::state::Work {
        j_update::state::Work {
            unsaved: self.history.is_dirty(),
            recording: self.take.is_some(),
            exporting: self.queue.unsettled() || !self.exports.is_idle(),
            other_job: self.lesson.is_some()
                || self.components.is_busy()
                || self.subtitles.jobs.as_ref().is_some_and(|p| !p.is_idle())
                || !self.prompts.is_empty(),
        }
    }

    fn install_update(&mut self, ctx: &egui::Context) {
        self.install_update_with(ctx, |app| app.save(false));
    }

    fn install_update_with(&mut self, ctx: &egui::Context, save: impl FnOnce(&mut Self) -> bool) {
        if !matches!(self.updates.state(), j_update::state::State::Ready(_)) {
            return;
        }
        let mut work = self.update_work();
        work.unsaved = false;
        if !work.can_install() {
            return;
        }
        if self.history.is_dirty() && !save(self) {
            if !self.prompts.is_empty() {
                self.updates.open = false;
            }
            return;
        }
        if let Some(prepared) = self.updates.prepare(self.update_work()) {
            *self.update_install.lock().expect("update request") = Some(prepared);
            self.closing = true;
            ctx.send_viewport_cmd(ViewportCommand::Close);
        }
    }

    /// Shows the first waiting prompt and acts on its answer.
    fn show_prompt(&mut self, ctx: &egui::Context) {
        let Some(prompt) = self.prompts.first() else {
            return;
        };
        let name = self.name();
        let (title, body, buttons, cancel): (_, Cow<str>, &[_], _) = match prompt {
            Prompt::Discard(_) => (
                tr!("prompt.unsaved"),
                tr!("prompt.unsaved_body", name = name).into(),
                &[
                    (tr!("prompt.save"), ButtonKind::Primary),
                    (tr!("prompt.cancel"), ButtonKind::Secondary),
                    (tr!("prompt.dont_save"), ButtonKind::Destructive),
                ],
                1,
            ),
            Prompt::Restore { path, .. } => (
                tr!("prompt.restore"),
                tr!(
                    "prompt.restore_body",
                    name = path
                        .as_deref()
                        .and_then(Path::file_stem)
                        .map_or(tr!("app.untitled").into(), |s| s.to_string_lossy())
                )
                .into(),
                &[
                    (tr!("prompt.restore_button"), ButtonKind::Primary),
                    (tr!("prompt.discard"), ButtonKind::Destructive),
                ],
                1,
            ),
            Prompt::Error(message) => (
                tr!("prompt.error"),
                message.clone().into(),
                &[(tr!("prompt.ok"), ButtonKind::Primary)],
                0,
            ),
            Prompt::About => (
                verbatim("jvid"),
                format!(
                    "{}\n\n{}\n{}",
                    tr!("about.version", version = jvid_update_config::VERSION),
                    tr!("about.samples"),
                    crate::samples::credits().join("\n")
                )
                .into(),
                &[
                    (tr!("prompt.ok"), ButtonKind::Primary),
                    (tr!("about.notices"), ButtonKind::Secondary),
                ],
                0,
            ),
            Prompt::Notices => (
                tr!("about.notices"),
                crate::notices::TEXT.into(),
                &[(tr!("prompt.ok"), ButtonKind::Primary)],
                0,
            ),
        };
        let dialog = Dialog {
            title,
            body: &body,
            buttons,
            cancel,
            long: *prompt == Prompt::Notices,
        };
        if let Some(answer) = dialog.show(ctx) {
            let prompt = self.prompts.remove(0);
            self.answer(prompt, answer);
        }
    }

    /// Acts on button `answer` of `prompt`, numbered as in [`Self::show_prompt`].
    fn answer(&mut self, prompt: Prompt, answer: usize) {
        match (prompt, answer) {
            (Prompt::Discard(then), 0) => {
                if self.save(false) {
                    self.proceed(then);
                }
            }
            (Prompt::Discard(then), 2) => {
                if let Some(p) = self.autosave_target() {
                    autosave::clear(&p);
                }
                self.proceed(then);
            }
            (Prompt::Restore { path, auto }, 0) => match project_file::load(&auto) {
                Ok(project) => {
                    if self.replace_project(project, path, false) {
                        self.history.mark_unsaved();
                    }
                }
                Err(e) => self.error(tr!("app.restore_failed", path = auto.display(), error = e)),
            },
            (Prompt::About, 1) => self.prompts.push(Prompt::Notices),
            (Prompt::Restore { path, .. }, 1) => {
                // Only an explicit recovery Discard rejects these versions. A failed load
                // keeps every recovery file and never touches the main project.
                if let Some(p) = path.as_ref().or(self.untitled.as_ref()) {
                    autosave::clear(p);
                }
            }
            _ => {}
        }
    }
}

impl App {
    fn frame(&mut self, ui: &mut Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        self.editor_context = Some(ctx.clone());
        self.updates.poll(&ctx);
        // A control key identifies coalescing within one pointer interaction only.
        if ctx.input(|i| i.pointer.any_pressed()) {
            self.history.end_gesture();
        }
        if let Some(e) = self.theme.poll(&ctx) {
            let until = ctx.input(|i| i.time) + TOAST_SECS;
            self.toasts.push((e, until));
        }
        if ctx.input(|i| i.viewport().close_requested()) && !self.closing {
            // Cancel this OS request even if finalization fails. Only an approved request is
            // reissued; no recording is left with an unfinalized WAV header on normal close.
            ctx.send_viewport_cmd(ViewportCommand::CancelClose);
            if !self.prompts.contains(&Prompt::Discard(Then::Close)) {
                self.discard_then(Then::Close);
            }
            if self.closing {
                ctx.send_viewport_cmd(ViewportCommand::Close);
            }
        }
        self.components.show(&ctx);
        let modal_owned_input = self.modal_owns_input(&ctx);
        if !modal_owned_input {
            self.lesson_keys(&ctx);
        }
        let was_closing = self.closing;
        self.show_prompt(&ctx);
        if self.closing && !was_closing {
            ctx.send_viewport_cmd(ViewportCommand::Close);
        }

        if !self.closing
            && !modal_owned_input
            && self
                .dock
                .find_active_focused()
                .is_some_and(|(_, t)| *t == Tab::Transcript)
        {
            self.transcript
                .copy_shortcut(&ctx, self.history.project(), self.timeline.selected());
        }
        let timeline = self
            .dock
            .find_active_focused()
            .is_some_and(|(_, t)| *t == Tab::Timeline);
        let pressed = if self.closing || modal_owned_input {
            Vec::new()
        } else {
            self.keymap.pressed(&ctx, timeline)
        };
        for id in pressed {
            self.run_action(id, false);
            // A shortcut can open a modal after this batch was collected. Stop
            // dispatch and release background focus before widgets see Space/Enter.
            if self.modal_owns_input(&ctx) {
                ctx.memory_mut(|m| {
                    if let Some(id) = m.focused() {
                        m.surrender_focus(id);
                    }
                });
                break;
            }
        }
        if !self.keymap.held(&ctx, "add_marker") {
            self.timeline.release_marker();
        }

        let dropped: Vec<_> = ctx.input(|i| {
            i.raw
                .dropped_files
                .iter()
                .map(|f| f.path().to_path_buf())
                .filter(|p| !p.as_os_str().is_empty())
                .collect()
        });
        if !dropped.is_empty() {
            if self.on_welcome {
                self.new_project(None);
            }
            self.import(dropped);
        }
        let now = ctx.input(|i| i.time);
        self.poll_take(&ctx);
        // The Program transport row's Record button shows the take Shift+R drives.
        self.preview.recording = self.take.as_ref().map(|t| {
            let level = self.timeline.level.unwrap_or(0.0);
            (t.began.elapsed(), level)
        });
        self.poll_import(now);
        self.poll_export(now);
        let target = self.autosave_target().filter(|_| !self.on_welcome);
        if let Some(due) = self.autosave.tick(&self.history, target.as_deref(), now) {
            ctx.request_repaint_after(due);
        }
        if self.importer.is_busy() || !self.toasts.is_empty() {
            ctx.request_repaint_after(std::time::Duration::from_millis(100));
        }

        egui::Panel::top("app_bar")
            .exact_size(size::APP_BAR)
            .frame(Frame::NONE.fill(color::ground()))
            .show_separator_line(false)
            .show(ui, |ui| self.app_bar(ui));

        if self.on_welcome {
            if let Some(a) = self.welcome.show(ui) {
                self.welcome_action(a);
            }
            self.show_command_palette(ui);
            self.show_toasts(&ctx);
            return;
        }
        // Offered on the first Welcome screen only, whatever left it.
        if self.welcome.tour {
            self.tour_offered();
        }

        let gutter = space::GUTTER as i8;
        let frame = Frame::NONE.fill(color::ground()).inner_margin(Margin {
            left: gutter,
            right: gutter,
            top: 0,
            bottom: gutter,
        });
        self.transcript
            .cache
            .set_settings(self.subtitles.transcript_settings());
        // Before the dock, so the Effects tab and Add Effect menu draw this frame's thumbnails.
        crate::effects::draw_thumbs(&ctx, &self.preview, self.bin.tab == 1);
        egui::CentralPanel::default().frame(frame).show(ui, |ui| {
            let (
                import,
                command,
                gesture,
                text_clip,
                relink,
                open,
                queue,
                transcript,
                highlights,
                tab_rects,
            ) = crate::editor::dock(ui, |ui| {
            let focused = self.dock.find_active_focused().map(|(_, t)| *t);
            let titles = dock_titles(ui, &self.dock);
            let active_tabs: HashSet<_> = self
                .dock
                .iter_leaves()
                .filter_map(|(_, leaf)| leaf.tabs.get(leaf.active.0).copied())
                .collect();
            let command = if active_tabs.contains(&Tab::Timeline) {
                None
            } else {
                self.timeline
                    .pending_action(ui.ctx(), self.history.project())
            };
            if !active_tabs.contains(&Tab::Preview)
                && let Some(t) = self.preview.hidden(
                    ui.ctx(),
                    self.history.project(),
                    self.timeline.playhead(),
                    self.preview_active == 0,
                )
            {
                self.timeline.seek(t);
            }
            let highlight_export = self.action_applicability("export_highlights", false);
            let mut viewer = Viewer {
                active_tabs,
                titles,
                tab_rects: Vec::new(),
                preview_views: self.preview_views,
                preview_active: &mut self.preview_active,
                focused,
                project: self.history.project(),
                importing: self.importer.is_busy(),
                bin: &mut self.bin,
                missing: &self.missing,
                relink: None,
                import_clicked: false,
                command,
                gesture: None,
                text_clip: None,
                open: None,
                preview: &mut self.preview,
                timeline: &mut self.timeline,
                keymap: &self.keymap,
                queue: &mut self.queue,
                queue_action: None,
                transcript: &mut self.transcript,
                captions: &mut self.captions,
                transcript_out: Default::default(),
                highlight_review: &mut self.highlight_review,
                highlight_revision: crate::highlight_review::ReviewRevision::current(
                    self.project_session,
                    &self.history,
                ),
                highlight_out: Default::default(),
                highlight_export,
            };
            ui.spacing_mut().item_spacing.x = 0.0;
            DockArea::new(&mut self.dock)
                .style(dock_style(ui.style()))
                .hidable_tab_bars(false)
                .draggable_tabs(!self.workspaces.is_maximized())
                .tab_context_menus(false)
                .show_close_buttons(!self.workspaces.is_maximized())
                .show_add_buttons(false)
                .show_leaf_close_all_buttons(false)
                .show_leaf_collapse_buttons(false)
                .show_inside(ui, &mut viewer);
(
                viewer.import_clicked,
                viewer.command,
                viewer.gesture,
                viewer.text_clip,
                viewer.relink,
                viewer.open,
                viewer.queue_action,
                viewer.transcript_out,
                viewer.highlight_out,
                viewer.tab_rects,
            )
            });
            paint_dock_rules(ui, &self.dock);
            if !self.workspaces.is_maximized() {
                dock_bottom_target(ui, &mut self.dock);
            }
            if let Some(tab) = self.reveal_panel.take()
                && let Some(path) = self.dock.find_tab(&tab)
                && let Ok(leaf) = self.dock.leaf_mut(path.node_path())
                && let Some((_, rect)) = tab_rects.iter().find(|(t, _)| *t == tab)
            {
                let strip = leaf.rect;
                let shift = if rect.left() < strip.left() {
                    rect.left() - strip.left()
                } else {
                    (rect.right() - strip.right()).max(0.0)
                };
                if shift.abs() > 0.5 {
                    leaf.scroll = (leaf.scroll - shift).min(0.0);
                    ui.ctx().request_repaint();
                }
            }
            if transcript.close {
                self.close_panel(Tab::Transcript);
            }
            if let Some(text) = transcript.export {
                self.export_transcript(&text);
            }
            if let Some(sources) = transcript.transcribe {
                self.subtitles.open_transcribe(sources);
            }
            if std::mem::take(&mut self.preview.record_clicked) && !self.closing {
                self.run_action("record", true);
            }
            let input = std::mem::take(&mut self.preview.recording_input);
            if (std::mem::take(&mut self.timeline.navigated) || input.seek.is_some())
                && self.finalize_take()
                && let Some(t) = input.seek
            {
                self.timeline.seek(t);
            }
            if let Some(id) = input.action {
                self.run_action(id, true);
            }
            self.queue_action(ui.ctx(), queue);
            if let Some(msg) = self.timeline.notice.take() {
                self.toasts.push((msg, now + TOAST_SECS));
            }
            if let Some(id) = self.timeline.reveal.take() {
                self.bin.selected = Some(id);
                self.run_action("focus_media", false);
            }
            // A sequence opens in the timeline rather than the source viewer.
            let nested = open.and_then(|id| self.history.project().asset(id)?.sequence);
            if let Some(id) = self.timeline.open_sequence.take().or(nested)
                && let Err(e) = self.history.open_sequence(id)
            {
                tracing::warn!("open sequence: {e}");
            }
            if let Some(id) = open.filter(|_| nested.is_none()) {
                self.preview.open(self.history.project(), id);
                if self.preview.source_asset() == Some(id) {
                    self.run_action("focus_source", false);
                }
            }
            let silence_cut = self.timeline.take_silence_cut()
                && command
                    .as_ref()
                    .is_some_and(|c| tutorial::silence_cut(c, self.history.project()));
            let detected_highlights = matches!(command.as_ref(), Some(Command::Batch(commands)) if !commands.is_empty() && commands.iter().all(|c| matches!(c, Command::AddMarker { .. })));
            let caption_edit = matches!(command, Some(Command::Caption(_)));
            let applied = match (command, gesture) {
                (Some(c), Some(k)) => Some(self.history.apply_coalesced(k, c)),
                (Some(c), None) => Some(self.history.apply(c)),
                (None, _) => None,
            };
            if let Some(stop) = self.highlight_review.audition_stop(
                crate::highlight_review::ReviewRevision::current(
                    self.project_session,
                    &self.history,
                ),
                self.timeline.playhead(),
                self.preview.playing(),
            ) {
                self.preview.program_action("shuttle_stop");
                self.timeline.seek(stop);
            }
            if let Some(r) = &applied {
                self.timeline.applied(r.is_ok());
                if r.is_ok() {
                    self.lesson_silence_cut(silence_cut);
                    if detected_highlights {
                        self.show_panel(Tab::Highlights);
                    }
                }
            }
            if highlights.export {
                self.run_action("export_highlights", false);
            }
            if let Some(span) = highlights.audition
                && !self.highlight_review.is_stale(crate::highlight_review::ReviewRevision::current(self.project_session, &self.history))
                && self.finalize_take()
            {
                self.preview_active = 1;
                self.preview.program_action("shuttle_stop");
                self.timeline.seek(span.0);
                self.preview.hidden(
                    ui.ctx(),
                    self.history.project(),
                    self.timeline.playhead(),
                    false,
                );
                self.highlight_review.begin_audition(
                    crate::highlight_review::ReviewRevision::current(
                        self.project_session,
                        &self.history,
                    ),
                    span,
                );
                self.preview.program_action("play_stop");
                ui.ctx().request_repaint();
            }
            if let Some(creation) = text_clip
                && let Err(e) = self.create_text(ui.ctx(), creation)
            {
                tracing::warn!("create text: {e}");
            }
            let hide = self.timeline.hide_region.take();
            if let Some(id) = hide.or(crate::hide_region::requested(ui.ctx()))
                && let Some(blur) = crate::hide_region::blur()
                && let Some(copy) = crate::hide_region::apply(&mut self.history, id, &blur)
                && let Some((_, c)) = self.history.project().sequence().clip(copy)
            {
                // Selected, with the playhead in it, so the mask's handles show to place it.
                let (start, end) = (c.start, c.end());
                self.timeline
                    .select_clip(self.history.project().sequence(), copy);
                let t = self.timeline.playhead();
                if !(start <= t && t < end) {
                    self.timeline.seek(start);
                }
            }
            if let Some(Err(e)) = applied {
                tracing::warn!("edit failed: {e}");
                // Refusals a bin drop or delete can meet, which nothing else explains.
                let msg = match e {
                    ModelError::Locked(_) => Some(tr!("timeline.track_locked").to_owned()),
                    ModelError::Cycle => Some(tr!("timeline.cycle").to_owned()),
                    ModelError::TooDeep => Some(tr!("timeline.too_deep", max = MAX_NEST_DEPTH)),
                    ModelError::SequenceOpen => Some(tr!("bin.sequence_open").to_owned()),
                    _ if caption_edit => crate::caption_workspace::error(&e),
                    _ => None,
                };
                if let Some(msg) = msg {
                    self.toasts.push((msg, now + TOAST_SECS));
                }
            }
            if import {
                self.import_dialog();
            }
            if std::mem::take(&mut self.timeline.export_subtitles) {
                self.run_action("export_subtitles", true);
            }
            if let Some(id) = relink {
                self.relink_dialog(id);
            }
            self.collection.show(ui.ctx(), &self.exports);
            self.workspaces.show(ui, &self.dock, Panels::default());
            if self.keymap_editor.show(ui, &mut self.keymap)
                && let Err(e) = keymap::save(&self.keymap)
            {
                tracing::warn!("keymap: can't save: {e}");
            }
            let selected = self.timeline.selected();
            if let Some(path) =
                self.subtitle_export
                    .show(ui, self.history.project(), self.path.as_deref())
            {
                self.toasts.push((
                    tr!("subtitle_export.saved", path = path.display()),
                    now + TOAST_SECS,
                ));
            }
            if !self.export_dialog.review_is_current(self.project_session, &self.history) {
                self.toasts.push((tr!("highlights.stale").to_owned(), now + TOAST_SECS));
            }
            if let Some((reqs, _)) = self
                .export_dialog
                .show(ui, self.history.project(), selected)
                && let Some(gpu) = self.preview.gpu()
            {
                for req in reqs {
                    self.queue_export(req, gpu.clone(), now);
                }
            }
            if let Some(jobs) = self.versions_dialog.show(ui, self.project_session, &self.history, self.preview.gpu()) {
                self.queue.versions(&self.exports, jobs, self.preview.gpu());
                self.show_panel(Tab::RenderQueue);
            }
            if !self.versions_dialog.is_open() && let Some(error) = self.versions_dialog.take_error() {
                self.toasts.push((error, now + TOAST_SECS));
            }
            if let Some(c) = self.settings_dialog.show(ui, self.history.project())
                && let Err(e) = self.history.apply(c)
            {
                tracing::warn!("edit failed: {e}");
            }
            let selected = self.timeline.selected();
            match self.subtitles.show(ui, self.history.project(), selected) {
                Some(Done::Edit(c)) => {
                    if let Err(e) = self.history.apply(*c) {
                        tracing::warn!("subtitles failed: {e}");
                    }
                }
                // Both paths have already saved exact source coverage in the shared store.
                Some(Done::Transcribed(done)) => drop(done),
                None => {}
            }
            if let Some(message) = self.subtitles.feedback.take() {
                self.toasts.push((message, now + TOAST_SECS));
            }
            let (language, input) = (&mut self.language, &mut self.input_device);
            let (theme, motion) = (&mut self.theme_setting, &mut self.reduce_motion);
            let changed =
                self.preferences
                    .show(ui, language, theme, motion, input, |key, value| {
                        let path = crate::settings_file::path()
                            .ok_or_else(|| std::io::Error::other(tr!("settings.no_config_dir")))?;
                        crate::settings_file::save_value_to(&path, key, value)
                    });
            if changed {
                self.theme = j_ui::themes::LiveTheme::new(&self.theme_setting);
            }
            let work = self.update_work();
            if self.updates.show(ui, work, self.settings_path.as_deref()) {
                self.install_update(&ctx);
            }
        });

        self.show_command_palette(ui);
        // Apply the release frame's final value before closing its undo gesture. This
        // also closes cancelled drags and controls that disappeared while held.
        if ctx.input(|i| !i.pointer.any_down()) {
            self.history.end_gesture();
        }
        self.lesson_frame(&ctx);
        if let Some(mut review) = self.speech_review.take() {
            let revision = crate::speech_review::Revision {
                session: self.project_session,
                history: self.history.rev(),
                transcript: self.transcript.review_revision(),
            };
            let output = review.show(
                &ctx,
                self.history.project(),
                revision,
                &mut self.timeline,
                &mut self.transcript,
            );
            if let Some(command) = output.command
                && let Err(error) = self.history.apply(command)
            {
                tracing::warn!("speech review apply failed: {error}");
            }
            if !output.close {
                self.speech_review = Some(review);
            }
        }
        if ctx.input(|i| !i.raw.hovered_files.is_empty()) {
            drop_overlay(&ctx);
        }
        self.show_toasts(&ctx);

        let dirty = if self.history.is_dirty() { " •" } else { "" };
        let title = tr!("app.window_title", name = self.name(), dirty = dirty);
        if title != self.window_title {
            ctx.send_viewport_cmd(ViewportCommand::Title(title.clone()));
            self.window_title = title;
        }
    }
}

impl eframe::App for App {
    fn ui(&mut self, ui: &mut Ui, frame: &mut eframe::Frame) {
        #[cfg(all(debug_assertions, feature = "hot-reload"))]
        subsecond::call(|| self.frame(ui, frame));
        #[cfg(not(all(debug_assertions, feature = "hot-reload")))]
        self.frame(ui, frame);
        window::resize(ui);
    }

    fn save(&mut self, storage: &mut dyn eframe::Storage) {
        crate::settings_file::save_workspaces(storage, &self.workspaces, &self.dock);
        eframe::set_value(storage, RECENT_KEY, &self.welcome.recent);
    }
}

#[cfg(test)]
mod speech_review_tests {
    use super::*;

    #[test]
    fn review_action_uses_shared_availability_and_preserves_focus_and_history() {
        let mut app = App::restore(None);
        assert!(
            !app.speech_review_applicability("review_speech_cuts")
                .unwrap()
                .is_enabled()
        );
        let (project, mic, _) = crate::subtitles::test_support::two_streams(false);
        app.history = History::new(project.clone());
        app.on_welcome = false;
        app.timeline.select_clip(project.sequence(), mic);
        app.focus_panel(Tab::Preview);
        app.preview_active = 0;
        let focused = app.dock.find_active_focused().map(|(_, t)| *t);
        assert!(
            app.speech_review_applicability("review_speech_cuts")
                .unwrap()
                .is_enabled()
        );
        app.keymap = Keymap::from_toml("review_speech_cuts = \"Ctrl+Alt+F8\"").unwrap();
        assert!(app.keymap.shortcut("review_speech_cuts").contains("F8"));
        app.run_action("review_speech_cuts", false);
        assert!(app.speech_review.is_some());
        assert_eq!(app.history.project(), &project);
        assert_eq!(app.history.rev(), 0);
        assert_eq!(app.preview_active, 0);
        assert_eq!(app.dock.find_active_focused().map(|(_, t)| *t), focused);
        app.speech_review = None;
        assert_eq!(app.history.project(), &project);
    }
}

#[derive(Clone, Copy)]
enum FileAction {
    New,
    Open,
    Save,
    SaveAs,
    Collect,
    Settings,
    Shortcuts,
}

/// Places a Soft menu trigger at the bar's vertical centre.
fn menu_button(ui: &mut Ui, name: &str, left: f32) -> egui::Response {
    let rect = ui.max_rect().with_min_x(left);
    ui.scope_builder(
        UiBuilder::new()
            .max_rect(rect)
            .layout(Layout::left_to_right(Align::Center)),
        |ui| {
            ui.spacing_mut().button_padding.x = space::S12;
            ui.visuals_mut().widgets.inactive.fg_stroke.color = color::ink_2();
            ui.add(
                egui::Button::new(egui::RichText::new(name).font(theme::body_strong()))
                    .frame_when_inactive(false)
                    .stroke(Stroke::NONE),
            )
        },
    )
    .inner
}

/// File > Reframe's frame shapes, width:height.
const REFRAME: [(&str, [u32; 2]); 3] = [("9:16", [9, 16]), ("1:1", [1, 1]), ("4:5", [4, 5])];

fn project_dialog() -> FileDialog {
    FileDialog::new().add_filter(tr!("app.project_filter"), &["jvid"])
}

/// Premiere's arrangement: media, preview and inspector over a full-width timeline.
pub fn default_dock() -> DockState<Tab> {
    let mut dock = DockState::new(vec![Tab::Preview]);
    let tree = dock.main_surface_mut();
    let [top, _] = tree.split_below(NodeIndex::root(), 0.62, vec![Tab::Timeline]);
    let [preview, _] = tree.split_left(top, 0.26, vec![Tab::Media]);
    tree.split_right(preview, 0.69, vec![Tab::Inspector]);
    dock
}

/// egui_dock's edge targets split a leaf, so offer a separate root-level destination.
/// Track only tab gestures: timeline tools and clip drags must never move a panel.
fn dock_bottom_target(ui: &Ui, dock: &mut DockState<Tab>) {
    let drag_id = egui::Id::new("dock_tab_drag");
    let drag = ui.ctx().data_mut(|d| d.get_temp::<(Tab, bool)>(drag_id));
    let Some((tab, mut active)) = drag else {
        return;
    };
    if ui.input(|i| i.key_pressed(egui::Key::Escape)) {
        ui.ctx().data_mut(|d| d.remove::<(Tab, bool)>(drag_id));
        return;
    }
    let released = ui.input(|i| i.pointer.primary_released());
    let down = ui.input(|i| i.pointer.primary_down());
    active |= ui.input(|i| i.pointer.is_decidedly_dragging());
    if down {
        ui.ctx().data_mut(|d| d.insert_temp(drag_id, (tab, active)));
    }
    if active && (down || released) {
        let root = dock.main_surface()[NodeIndex::root()].rect().unwrap();
        let target = egui::Rect::from_min_max(
            egui::pos2(root.left(), root.bottom() - size::HEADER),
            root.max,
        );
        let hovered = ui
            .ctx()
            .pointer_hover_pos()
            .is_some_and(|p| target.contains(p));
        let painter = ui
            .ctx()
            .layer_painter(egui::LayerId::new(egui::Order::Tooltip, drag_id));
        if hovered {
            let preview = egui::Rect::from_min_max(
                egui::pos2(root.left(), root.bottom() - root.height() * 0.38),
                root.max,
            );
            painter.rect_filled(preview, 0.0, color::light_blue().gamma_multiply(0.3));
        }
        painter.rect_filled(target, 0.0, color::raised());
        painter.rect_stroke(
            target,
            0.0,
            theme::hairline(ui.ctx(), color::light_blue()),
            egui::StrokeKind::Inside,
        );
        let label = tr!("panel.dock_bottom");
        ui.interact(target, drag_id.with("target"), egui::Sense::hover())
            .widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Label, true, label));
        painter.text(
            target.center(),
            Align2::CENTER_CENTER,
            label,
            theme::body(),
            color::ink(),
        );
        if released
            && hovered
            && let Some(path) = dock.find_tab(&tab)
        {
            // Resolve after the library's leaf drop, then prune the old leaf before splitting
            // the root. Existing groups, open panels and their order stay in the tree.
            dock.remove_tab(path);
            dock.main_surface_mut()
                .split_below(NodeIndex::root(), 0.62, vec![tab]);
            if let Some(path) = dock.find_tab(&tab) {
                dock.set_active_tab(path).ok();
                dock.set_focused_node_and_surface(path.node_path());
            }
            ui.ctx().request_repaint();
        }
    }
    if !down {
        ui.ctx().data_mut(|d| d.remove::<(Tab, bool)>(drag_id));
    }
}

/// Dock strips use the same tokens as panel controls. Overflow scrolls horizontally.
fn dock_style(egui_style: &egui::Style) -> egui_dock::Style {
    let mut s = egui_dock::Style::from_egui(egui_style);
    s.dock_area_padding = None;
    s.main_surface_border_stroke = Stroke::NONE;
    s.separator.width = 0.0;
    s.separator.extra_interact_width = space::S8;
    // Dragging a divider stops where the smaller side reaches the panel minimum.
    s.separator.extra = size::PANEL_MIN;
    s.separator.color_idle = egui::Color32::TRANSPARENT;
    s.separator.color_hovered = egui::Color32::TRANSPARENT;
    s.separator.color_dragged = egui::Color32::TRANSPARENT;
    let body = &mut s.tab.tab_body;
    body.inner_margin = Margin::ZERO;
    body.stroke = Stroke::NONE;
    body.bg_fill = egui::Color32::TRANSPARENT;
    s.tab_bar.height = size::HEADER;
    s.tab_bar.inner_margin = Margin::ZERO;
    s.tab_bar.fill_tab_bar = true;
    s.tab_bar.bg_fill = color::panel();
    s.tab_bar.corner_radius = egui::CornerRadius::ZERO;
    s.tab_bar.hline_color = egui::Color32::TRANSPARENT;
    s.tab_bar.show_scroll_bar_on_overflow = true;
    s.tab.spacing = 0.0;
    s.tab.minimum_width = Some(size::TAB_MIN);
    for (state, ink, fill) in [
        (&mut s.tab.active, color::ink(), color::raised()),
        (&mut s.tab.focused, color::ink(), color::raised()),
        (&mut s.tab.inactive, color::ink_2(), color::panel()),
        (&mut s.tab.hovered, color::ink_2(), color::selection_fill()),
        (
            &mut s.tab.active_with_kb_focus,
            color::ink(),
            color::selection_fill(),
        ),
        (
            &mut s.tab.focused_with_kb_focus,
            color::ink(),
            color::selection_fill(),
        ),
        (
            &mut s.tab.inactive_with_kb_focus,
            color::ink_2(),
            color::selection_fill(),
        ),
    ] {
        state.text_color = ink;
        state.bg_fill = fill;
        state.outline_color = egui::Color32::TRANSPARENT;
        state.corner_radius = egui::CornerRadius::ZERO;
    }
    s.buttons.close_tab_color = color::ink_2();
    s.buttons.close_tab_active_color = color::ink();
    s.buttons.close_tab_bg_fill = color::raised();
    s.overlay.selection_color = color::light_blue().gamma_multiply(0.3);
    s.overlay.overlay_type = egui_dock::OverlayType::HighlightedAreas;
    s.overlay.button_color = color::raised();
    s.overlay.button_border_stroke = Stroke::new(1.0, color::light_blue());
    s
}

fn paint_dock_rules(ui: &Ui, dock: &DockState<Tab>) {
    let Some(root) = dock
        .main_surface()
        .root_node()
        .and_then(egui_dock::Node::rect)
    else {
        return;
    };
    let px = ui.pixels_per_point().recip();
    let painter = ui.painter();
    let border = color::border();
    for (path, leaf) in dock.iter_leaves() {
        if !path.surface.is_main() {
            continue;
        }
        let rect = leaf.rect;
        // Paint each shared edge once, inside the pane that starts there.
        if rect.left() > root.left() {
            painter.rect_filled(rect.with_max_x(rect.left() + px), 0.0, border);
        }
        if rect.top() > root.top() {
            painter.rect_filled(rect.with_max_y(rect.top() + px), 0.0, border);
        }
        // The header divider indicates which pane owns keyboard shortcuts.
        let ink = if dock.focused_leaf() == Some(path) {
            color::blue()
        } else {
            border
        };
        let bottom = rect.top() + size::HEADER;
        painter.rect_filled(
            egui::Rect::from_x_y_ranges(rect.x_range(), bottom - px..=bottom),
            0.0,
            ink,
        );
    }
}

/// Fit translated titles to their share of the strip.
fn dock_titles(ui: &Ui, dock: &DockState<Tab>) -> std::collections::HashMap<Tab, egui::WidgetText> {
    let font = theme::with_component_style(theme::ComponentStyle::Soft, theme::body_strong);
    let mut tabs = std::collections::HashMap::new();
    for (_, leaf) in dock.iter_leaves() {
        let width = (leaf.rect.width() / leaf.tabs.len() as f32).max(size::TAB_MIN);
        for tab in &leaf.tabs {
            let close = if matches!(
                tab,
                Tab::Transcript | Tab::RenderQueue | Tab::Highlights | Tab::Captions
            ) {
                size::CONTROL
            } else {
                0.0
            };
            let galley = j_ui::widgets::fit_text(
                ui,
                tab.title(),
                font.clone(),
                egui::Color32::PLACEHOLDER,
                width - 16.0 - close,
            );
            tabs.insert(*tab, galley.into());
        }
    }
    tabs
}

struct Viewer<'a> {
    active_tabs: HashSet<Tab>,
    titles: std::collections::HashMap<Tab, egui::WidgetText>,
    tab_rects: Vec<(Tab, egui::Rect)>,
    preview_views: &'static [&'static str],
    preview_active: &'a mut usize,
    focused: Option<Tab>,
    project: &'a Project,
    importing: bool,
    bin: &'a mut MediaBin,
    missing: &'a HashSet<PathBuf>,
    relink: Option<AssetId>,
    import_clicked: bool,
    command: Option<Command>,
    /// Set when `command` continues a drag, so the drag is one undo step.
    gesture: Option<jvid_core::history::GestureKey>,
    text_clip: Option<text_tools::Creation>,
    open: Option<jvid_core::model::AssetId>,
    preview: &'a mut Preview,
    timeline: &'a mut Timeline,
    keymap: &'a Keymap,
    queue: &'a mut crate::export::queue::Queue,
    queue_action: Option<QueueAction>,
    transcript: &'a mut crate::transcript::TranscriptPanel,
    captions: &'a mut crate::caption_workspace::CaptionWorkspace,
    transcript_out: crate::transcript::Output,
    highlight_review: &'a mut crate::highlight_review::HighlightReview,
    highlight_revision: crate::highlight_review::ReviewRevision,
    highlight_out: crate::highlight_review::Output,
    highlight_export: Applicability,
}

impl TabViewer for Viewer<'_> {
    type Tab = Tab;

    fn id(&mut self, tab: &mut Tab) -> egui::Id {
        egui::Id::new(*tab)
    }

    fn title(&mut self, tab: &mut Tab) -> egui::WidgetText {
        self.titles
            .get(tab)
            .cloned()
            .unwrap_or_else(|| tab.title().into())
    }

    fn is_closeable(&self, tab: &Tab) -> bool {
        matches!(
            tab,
            Tab::Transcript | Tab::RenderQueue | Tab::Highlights | Tab::Captions
        )
    }

    fn allowed_in_windows(&self, _tab: &mut Tab) -> bool {
        false
    }

    fn on_tab_button(&mut self, tab: &mut Tab, response: &egui::Response) {
        self.tab_rects.push((*tab, response.rect));
        // egui_dock replaces the response id once the tab is floating under the pointer.
        // Remember the title pressed before that replacement, excluding its close button.
        if response.is_pointer_button_down_on()
            && response.ctx.input(|i| i.pointer.primary_pressed())
        {
            response
                .ctx
                .data_mut(|d| d.insert_temp(egui::Id::new("dock_tab_drag"), (*tab, false)));
        }
        response
            .widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, true, tab.title()));
        response.ctx.accesskit_node_builder(response.id, |node| {
            node.set_role(egui::accesskit::Role::Tab);
            node.set_selected(self.active_tabs.contains(tab));
        });
        if self.is_closeable(tab) {
            // egui_dock supplies the hit target but no accessible name for its close button.
            let mut close = response.clone();
            close.id = response.id.with("close-button");
            close.rect = egui::Rect::from_center_size(
                response.rect.right_center() - vec2(size::CONTROL / 2.0, 0.0),
                egui::Vec2::splat(size::CONTROL),
            );
            let name = match tab {
                Tab::Transcript => tr!("transcript.close"),
                Tab::Highlights => tr!("highlights.close"),
                Tab::Captions => tr!("captions.close"),
                _ => tr!("export.close_queue"),
            };
            close.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, true, name));
        }
        response.clone().on_hover_ui(|ui| {
            ui.label(tab.title());
            ui.label(tr!("panel.drag_tab"));
        });
        if response.clicked() {
            // Dock focus routes shortcuts; a tab button must not retain text/widget focus.
            response.ctx.memory_mut(|m| {
                if let Some(id) = m.focused() {
                    m.surrender_focus(id);
                }
            });
            self.focused = Some(*tab);
        }
    }

    fn ui(&mut self, ui: &mut Ui, tab: &mut Tab) {
        let rect = ui.max_rect();
        ui.painter().rect_filled(rect, 0.0, color::panel());
        tutorial::anchor(ui.ctx(), tab.anchor(), ui.max_rect());
        let focused = self.focused == Some(*tab);
        if *tab == Tab::Media {
            self.bin.set_library_keymap(self.keymap);
            self.bin.text_thumbs(self.preview, self.project);
            // The Scopes tab, fourth in the bin.
            self.preview.scopes_open(self.bin.tab == 3);
            let selected = self.timeline.selected();
            self.bin.fx_apply = !crate::inspector::video_clips(self.project, selected).is_empty();
            let r = self
                .bin
                .show_docked(ui, self.project, focused, self.importing, self.missing);
            self.import_clicked |= r.import;
            // The Source tab may have set one this frame too.
            self.command = r.command.or(self.command.take());
            if let Some((name, text)) = r.text_clip {
                self.text_clip = Some(text_tools::Creation {
                    name,
                    text,
                    at: None,
                });
            }
            if let Some(stem) = r.apply_effect {
                let selected = self.timeline.selected();
                let add = crate::inspector::add_effect(self.project, selected, &stem);
                self.command = add.or(self.command.take());
            }
            self.relink = r.relink;
            self.open = r.open;
            if r.thumbs {
                self.preview.refresh_thumb();
            }
            return;
        }
        if *tab == Tab::RenderQueue {
            let can_export =
                self.project.sequence().duration() > Time(0) && self.preview.gpu().is_some();
            self.queue_action = self.queue.panel_docked(ui, focused, can_export);
            return;
        }
        if *tab == Tab::Captions {
            let out = self.captions.show_docked(
                ui,
                self.project,
                self.timeline.selected(),
                self.timeline.playhead(),
                focused,
            );
            if let Some(t) = out.seek {
                self.timeline.seek(t);
            }
            if let Some(command) = out.command {
                self.command = Some(command);
                self.gesture = out.gesture;
            }
            return;
        }
        if *tab == Tab::Transcript {
            let (selected, t) = (self.timeline.selected(), self.timeline.playhead());
            let mut out = self
                .transcript
                .show_docked(ui, self.project, selected, t, focused);
            if let Some(t) = out.seek.take() {
                self.timeline.seek(t);
            }
            self.command = out.command.take().or(self.command.take());
            self.transcript_out = out;
            return;
        }
        if *tab == Tab::Highlights {
            let mut out = self.highlight_review.show_docked(
                ui,
                self.project,
                self.highlight_revision,
                focused,
                self.highlight_export,
                self.keymap,
            );
            if let Some((command, gesture)) = out.command.take() {
                self.command = Some(command);
                self.gesture = gesture;
            }
            self.highlight_out = out;
            return;
        }
        if *tab == Tab::Timeline {
            let edit = crate::editor::dock(ui, |ui| {
                self.timeline
                    .show_with_tools(ui, self.project, self.missing, self.keymap)
            });
            if let Some((command, gesture)) = edit {
                self.command = Some(command);
                self.gesture = gesture;
            }
            return;
        }
        let source_tab = self.preview_views.get(*self.preview_active) == Some(&"source");
        let views: Vec<&str> = self.preview_views.iter().map(|v| view_title(v)).collect();
        let panel = match (*tab, views.as_slice()) {
            (Tab::Preview, [one]) => Panel::titled(one),
            (Tab::Preview, views) => Panel::tabbed(views, self.preview_active),
            _ => Panel::titled(tab.title()),
        };
        let panel = panel.focused(focused).embedded(true);
        let (actions, on) = self.preview.compare_actions();
        let panel = if *tab == Tab::Preview && !source_tab {
            panel.actions(&actions).on(&on)
        } else {
            panel
        };
        if *tab == Tab::Preview && source_tab {
            panel.show(ui, |ui| {
                if let Some(c) =
                    self.preview
                        .show_source(ui, self.project, self.missing, self.keymap)
                {
                    self.command = Some(c);
                }
            });
            return;
        }
        if *tab == Tab::Preview {
            // While a clip edge is dragged, the frame at the trim point.
            let trim = self.timeline.trim_frame(self.project);
            let trim = trim.and_then(|(a, t)| {
                let a = self.project.asset(a)?;
                let video = a.probe.as_ref().is_none_or(|p| p.width.is_some());
                Some((a.path.as_path(), t, video))
            });
            let offline = trim.is_some_and(|(p, ..)| self.missing.contains(p));
            let r = panel.show(ui, |ui| {
                let frame = self.preview.project_rect(ui, self.project.settings());
                let head = self.timeline.playhead();
                let shown =
                    self.preview
                        .show_program(ui, self.project, head, trim, offline, self.keymap);
                if let Some(t) = shown {
                    self.timeline.seek(t);
                }
                let t = self.timeline.playhead();
                if egui::DragAndDrop::has_payload_of_type::<crate::effects::Drag>(ui.ctx()) {
                    if let Some(c) = crate::effects::drag::program_drop(
                        ui,
                        self.project,
                        self.timeline.selected(),
                        t,
                        frame,
                    ) {
                        (self.command, self.gesture) = (Some(c), None);
                    }
                    return;
                }
                if crate::handles::editing(ui.ctx()) {
                    if let Some((c, g)) = crate::handles::edit_text(ui, self.project, t, frame) {
                        (self.command, self.gesture) = (Some(c), g);
                    }
                    return;
                }
                if self.timeline.tool() == crate::timeline::Tool::Text {
                    if ui.input(|i| i.key_pressed(egui::Key::Escape)) {
                        self.timeline.action("selection_tool", self.project);
                    } else {
                        self.text_clip = text_tools::canvas(ui, frame).or(self.text_clip.take());
                        return;
                    }
                }
                let selected = self.timeline.selected();
                let (annotation, endpoint) =
                    crate::annotations::show(ui, self.project, selected, t, frame);
                if let Some((c, g)) = annotation {
                    (self.command, self.gesture) = (Some(c), g);
                }
                if !endpoint
                    && let Some((c, g)) =
                        crate::handles::show(ui, self.project, selected, t, frame, &|c| {
                            let a = self.project.asset(c.asset)?;
                            self.timeline.strip_frame(a, c.source_at(t))
                        })
                {
                    (self.command, self.gesture) = (Some(c), g);
                }
                // After the handles, so an Alt-drag draws a zoom instead of moving the clip.
                if let Some(c) = crate::zoom::show(ui, self.project, selected, t, frame) {
                    (self.command, self.gesture) = (Some(c), None);
                }
                // After the zoom, so Alt on a mask handle breaks its tangents instead.
                if let Some((c, g)) = crate::masks::show(ui, self.project, selected, t, frame) {
                    (self.command, self.gesture) = (Some(c), g);
                }
                if let Some(c) =
                    crate::framing::program_menu(ui, self.project, self.timeline, frame)
                {
                    (self.command, self.gesture) = (Some(c), None);
                }
                tutorial::ghost(ui, frame, self.project.settings().width);
                // With room for the handles just outside the frame.
                let view = frame
                    .expand(crate::editor::tokens::space::S12)
                    .intersect(ui.clip_rect());
                tutorial::anchor(ui.ctx(), "preview.frame", view);
                if let Some((id, at)) =
                    crate::handles::double_clicked_text(ui, self.project, t, frame)
                {
                    self.timeline.select_clip(self.project.sequence(), id);
                    crate::handles::start_editing(ui.ctx(), self.project, id, at);
                }
            });
            if let Some(i) = r.action {
                self.preview.toggle_compare(i);
                ui.ctx().request_repaint();
            }
            return;
        }
        if *tab == Tab::Inspector {
            let solid = self.bin.selected.and_then(|id| self.project.asset(id));
            let sel =
                crate::inspector::Selection::new(self.project, self.timeline.selected(), solid);
            let panes = sel.panes();
            let labels: Vec<String> = panes.iter().map(|p| sel.label(*p)).collect();
            let labels: Vec<&str> = labels.iter().map(String::as_str).collect();
            let shown = crate::inspector::active(ui.ctx(), &panes);
            let mut active = shown;
            let panel = if panes.is_empty() {
                Panel::body()
            } else {
                Panel::tabbed(&labels, &mut active).wide(true)
            };
            // The new tab shows next frame; the click already repaints.
            panel.focused(focused).embedded(true).show(ui, |ui| {
                let t = self.timeline.playhead();
                let pane = panes.get(shown).copied();
                let (edit, seek) = if pane.is_none() {
                    crate::inspector::show(ui, &sel, pane, t)
                } else {
                    egui::ScrollArea::vertical()
                        .auto_shrink(false)
                        .show(ui, |ui| crate::inspector::show(ui, &sel, pane, t))
                        .inner
                };
                if let Some((c, g)) = edit {
                    (self.command, self.gesture) = (Some(c), g);
                }
                if let Some(t) = seek {
                    self.timeline.seek(t);
                }
            });
            if active != shown {
                crate::inspector::choose(ui.ctx(), panes[active]);
            }
            return;
        }
        // shortcut: panels are empty shells; their content lands in later issues.
        panel.show(ui, |_| {});
    }

    fn clear_background(&self, _tab: &Tab) -> bool {
        false
    }

    fn scroll_bars(&self, _tab: &Tab) -> [bool; 2] {
        [false, false]
    }
}

/// A Light Blue outline over the window while files are dragged over it.
fn drop_overlay(ctx: &egui::Context) {
    let painter = ctx.layer_painter(egui::LayerId::new(
        egui::Order::Foreground,
        egui::Id::new("drop"),
    ));
    let rect = ctx.content_rect().shrink(space::GUTTER);
    let corner = egui::CornerRadius::same(crate::editor::tokens::radius::PANEL);
    painter.rect_filled(rect, corner, color::blue().gamma_multiply(0.08));
    painter.rect_stroke(
        rect,
        corner,
        Stroke::new(2.0, color::light_blue()),
        egui::StrokeKind::Inside,
    );
    painter.text(
        rect.center(),
        Align2::CENTER_CENTER,
        tr!("app.drop_to_import"),
        theme::title(),
        color::ink(),
    );
}

impl App {
    /// Error toasts stacked bottom-right, newest at the bottom.
    fn show_toasts(&mut self, ctx: &egui::Context) {
        let mut dismiss = None;
        let mut y = -space::S16;
        for (i, (msg, _)) in self.toasts.iter().enumerate().rev() {
            let r = egui::Area::new(egui::Id::new(("toast", i)))
                .anchor(Align2::RIGHT_BOTTOM, vec2(-space::S16, y))
                .order(egui::Order::Foreground)
                .show(ctx, |ui| {
                    egui::Frame::popup(ui.style())
                        .fill(color::raised())
                        .inner_margin(Margin::same(space::S12 as i8))
                        .show(ui, |ui| {
                            ui.set_max_width(360.0);
                            ui.horizontal(|ui| {
                                let size = egui::Vec2::splat(j_ui::tokens::size::icon());
                                let (slot, _) = ui.allocate_exact_size(size, egui::Sense::hover());
                                j_ui::widgets::paint_icon(
                                    ui.painter(),
                                    slot.center(),
                                    icon::CIRCLE_ALERT,
                                    color::red(),
                                );
                                ui.add(egui::Label::new(msg.as_str()).wrap());
                                if ui.add(Button::icon(icon::X, tr!("app.dismiss"))).clicked() {
                                    dismiss = Some(i);
                                }
                            });
                        });
                });
            y -= r.response.rect.height() + space::S8;
        }
        if let Some(i) = dismiss {
            self.toasts.remove(i);
        }
    }
}

/// The same supplied artwork used for the Windows executable and installer.
fn app_icon() -> egui::IconData {
    let image = brand::artwork()
        .resize(256, 256, image::imageops::FilterType::Lanczos3)
        .into_rgba8();
    egui::IconData {
        width: image.width(),
        height: image.height(),
        rgba: image.into_raw(),
    }
}

#[cfg(test)]
mod palette_tests {
    use super::*;
    use egui::{Event, Key, Modifiers};
    use egui_kittest::Harness;
    use jvid_core::model::{AssetId, ProbeInfo};
    use jvid_core::time::{FLICKS_PER_SECOND, Rate};

    #[test]
    fn collection_executes_from_every_panel_without_changing_project() {
        for focus in [
            "focus_media",
            "focus_inspector",
            "focus_source",
            "focus_timeline",
        ] {
            let mut app = App::restore(None);
            app.run_action(focus, false);
            let before = app.history.project().clone();
            assert!(
                app.action_applicability("collect_project", false)
                    .is_enabled(),
                "{focus}"
            );
            app.run_action("collect_project", false);
            assert!(app.collection.is_open(), "{focus}");
            assert_eq!(app.history.project(), &before);
            assert!(!app.history.can_undo());
        }
    }

    #[test]
    fn export_versions_uses_shared_dispatch_and_closes_stale_modal() {
        if !j_ui::test_support::gpu() {
            return;
        }
        let mut h = Harness::builder()
            .with_size([960.0, 600.0])
            .wgpu()
            .build_eframe(|cc| App::new(cc, &Default::default()));
        h.run_steps(3);
        let ctx = h.ctx.clone();
        let app = h.state_mut();
        assert!(
            !app.action_applicability("export_versions", false)
                .is_enabled()
        );
        app.on_welcome = false;
        app.history
            .apply(Command::AddSolid {
                name: "Versions".into(),
                color: [0.15, 0.3, 0.6, 1.0],
            })
            .unwrap();
        let asset = app.history.project().assets()[0].id;
        let placement = app
            .history
            .project()
            .placement(asset, Time(0), false, None, false)
            .unwrap();
        app.history.apply(Command::Place(placement)).unwrap();
        let original = app.history.project().clone();
        assert!(
            app.action_applicability("export_versions", false)
                .is_enabled()
        );
        assert!(
            !app.action_applicability("export_highlight_versions", false)
                .is_enabled()
        );
        app.run_action("export_versions", false);
        assert!(app.versions_dialog.is_open());
        assert!(app.modal_owns_input(&ctx));
        h.run_steps(3);
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/multiversion-export");
        std::fs::create_dir_all(&dir).unwrap();
        h.render()
            .unwrap()
            .save(dir.join("app_versions_960x600.png"))
            .unwrap();
        assert_eq!(h.state().history.project(), &original);
        h.state_mut()
            .history
            .apply(Command::SetInOut {
                in_point: Some(Time(FLICKS_PER_SECOND)),
                out_point: None,
            })
            .unwrap();
        h.run_steps(2);
        assert!(!h.state().versions_dialog.is_open());
    }

    #[test]
    fn highlight_review_dispatch_opens_panel_and_rejects_export_after_edit() {
        use egui_kittest::kittest::Queryable;
        if !j_ui::test_support::gpu() {
            return;
        }
        let mut h = Harness::builder()
            .with_size([960.0, 600.0])
            .wgpu()
            .build_eframe(|cc| App::new(cc, &Default::default()));
        h.run_steps(3);
        let app = h.state_mut();
        app.on_welcome = false;
        app.history
            .apply(Command::AddSolid {
                name: "Review".into(),
                color: [0.15, 0.3, 0.6, 1.0],
            })
            .unwrap();
        let asset = app.history.project().assets()[0].id;
        let placement = app
            .history
            .project()
            .placement(asset, Time(0), false, None, false)
            .unwrap();
        app.history.apply(Command::Place(placement)).unwrap();
        app.history
            .apply(Command::AddMarker {
                time: Time(FLICKS_PER_SECOND),
                duration: Time(FLICKS_PER_SECOND),
                name: "Manual Highlight".into(),
            })
            .unwrap();
        assert!(
            app.action_applicability("review_highlights", false)
                .is_enabled()
        );
        app.run_action("review_highlights", false);
        let project = app.history.project().clone();
        h.run_steps(2);
        h.get_by_role_and_label(egui::accesskit::Role::Button, "Audition");
        assert_eq!(h.state().history.project(), &project);
        assert!(h.state().dock.find_tab(&Tab::Highlights).is_some());
        let dir =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/highlight-review");
        std::fs::create_dir_all(&dir).unwrap();
        h.render()
            .unwrap()
            .save(dir.join("app_highlights_960x600.png"))
            .unwrap();
        let app = h.state_mut();
        assert!(
            app.action_applicability("export_highlights", false)
                .is_enabled()
        );
        app.run_action("export_highlights", false);
        assert!(app.export_dialog.is_open());
        let mut marker = app.history.project().sequence().markers()[0].clone();
        marker.time = Time(2 * FLICKS_PER_SECOND);
        app.history.apply(Command::SetMarker(marker)).unwrap();
        assert!(
            !app.action_applicability("export_highlights", false)
                .is_enabled()
        );
        h.run_steps(3);
        assert!(!h.state().export_dialog.is_open());
        h.render()
            .unwrap()
            .save(dir.join("app_highlights_stale.png"))
            .unwrap();
        assert!(h.state().highlight_review.is_stale(
            crate::highlight_review::ReviewRevision::current(
                h.state().project_session,
                &h.state().history
            )
        ));
        let refresh = h
            .query_by_label("Use Current Highlights")
            .expect("review refresh button missing; see stale artifact");
        refresh.click();
        h.run_steps(3);
        assert!(
            h.state_mut()
                .action_applicability("export_highlights", false)
                .is_enabled()
        );
        let app = h.state_mut();
        app.close_panel(Tab::Highlights);
        app.reset_layout();
        assert!(app.dock.find_tab(&Tab::Highlights).is_none());
        app.new_project(None);
        assert!(app.highlight_review.selected().is_empty());
    }

    #[test]
    fn applicability_matches_focused_source_program_and_explicit_menu_targets() {
        let mut app = App::restore(None);
        app.history
            .apply(Command::Import(vec![(
                "/missing/palette-fixture.mkv".into(),
                ProbeInfo {
                    duration: Time(10 * FLICKS_PER_SECOND),
                    frame_rate: Some(Rate::new(25, 1)),
                    ..Default::default()
                },
            )]))
            .unwrap();
        app.preview.open(app.history.project(), AssetId(1));
        app.run_action("focus_source", false);
        assert!(app.action_applicability("mark_in", false).is_enabled());
        assert!(!app.action_applicability("snapping", false).is_enabled());
        assert!(app.action_applicability("snapping", true).is_enabled());
        app.run_action("step_forward", false);
        app.run_action("mark_in", false);
        let source_in = app.history.project().asset(AssetId(1)).unwrap().in_point;
        assert_eq!(source_in, Some(Rate::new(25, 1).time_floor(1)));
        assert_eq!(app.history.project().sequence().in_point(), None);
        app.run_action("focus_program", false);
        assert!(app.action_applicability("mark_in", false).is_enabled());
        assert_eq!(
            app.history.project().asset(AssetId(1)).unwrap().in_point,
            source_in
        );
        app.run_action("focus_inspector", false);
        assert!(!app.action_applicability("mark_in", false).is_enabled());
        assert!(app.action_applicability("mark_in", true).is_enabled());
        assert!(!app.action_applicability("export", false).is_enabled());
        assert!(!app.action_applicability("copy", true).is_enabled());
    }

    #[test]
    fn remapped_palette_shortcut_executes_existing_action_and_restores_panel_focus() {
        let mut h = Harness::builder()
            .with_size([800.0, 600.0])
            .build_eframe(|cc| App::new(cc, &Default::default()));
        h.run();
        h.state_mut().on_welcome = false;
        h.state_mut().keymap = Keymap::from_toml("command_palette = \"Ctrl+Shift+F9\"").unwrap();
        h.state_mut().focus_panel(Tab::Timeline);
        h.run();
        let project = h.state().history.project().clone();
        h.key_press_modifiers(Modifiers::COMMAND | Modifiers::SHIFT, Key::F9);
        h.run_steps(2);
        assert!(h.state().command_palette.is_open());
        assert_eq!(
            h.state_mut().dock.find_active_focused().map(|(_, t)| *t),
            Some(Tab::Timeline)
        );
        h.event(Event::Text("blade".into()));
        h.run();
        let previous_tool = h.state().timeline.tool();
        h.key_press(Key::Enter);
        h.run_steps(2);
        assert!(!h.state().command_palette.is_open());
        assert_ne!(h.state().timeline.tool(), previous_tool);
        assert_eq!(h.state().timeline.tool(), crate::timeline::Tool::Razor);
        assert_eq!(
            h.state().history.project(),
            &project,
            "view state does not alter content"
        );
        assert_eq!(
            h.state_mut().dock.find_active_focused().map(|(_, t)| *t),
            Some(Tab::Timeline)
        );

        // The same remapped shortcut belongs to a text field while typing.
        h.state_mut().run_action("command_palette", false);
        h.run_steps(2);
        assert!(h.ctx.text_edit_focused());
        h.key_press_modifiers(Modifiers::COMMAND | Modifiers::SHIFT, Key::F9);
        h.run();
        assert!(h.state().command_palette.is_open());
        h.key_press(Key::Escape);
        h.run_steps(2);
        assert!(!h.state().command_palette.is_open());
        h.state_mut().keymap = Keymap::from_toml("command_palette = \"\"").unwrap();
        h.key_press_modifiers(Modifiers::COMMAND | Modifiers::SHIFT, Key::P);
        h.run();
        assert!(!h.state().command_palette.is_open());
    }

    #[test]
    fn palette_preserves_source_program_routing_and_undoable_persisted_marks() {
        let directory = tempfile::tempdir().unwrap();
        let mut h = Harness::builder()
            .with_size([800.0, 600.0])
            .build_eframe(|cc| App::new(cc, &Default::default()));
        h.run();
        let app = h.state_mut();
        app.on_welcome = false;
        app.history
            .apply(Command::Import(vec![(
                directory.path().join("palette-source.mkv"),
                ProbeInfo {
                    duration: Time(10 * FLICKS_PER_SECOND),
                    frame_rate: Some(Rate::new(25, 1)),
                    ..Default::default()
                },
            )]))
            .unwrap();
        app.preview.open(app.history.project(), AssetId(1));
        app.run_action("focus_source", false);
        h.run();
        let pick_mark_in = |h: &mut Harness<'_, App>| {
            h.state_mut().run_action("command_palette", false);
            h.run_steps(2);
            h.event(Event::Text("mark_in".into()));
            h.run();
            h.key_press(Key::Enter);
            h.run_steps(2);
            assert!(!h.state().command_palette.is_open());
        };
        pick_mark_in(&mut h);
        assert_eq!(h.state().preview_active, 0);
        assert_eq!(
            h.state()
                .history
                .project()
                .asset(AssetId(1))
                .unwrap()
                .in_point,
            Some(Time(0))
        );
        assert_eq!(h.state().history.project().sequence().in_point(), None);
        h.state_mut().run_action("focus_program", false);
        h.run();
        pick_mark_in(&mut h);
        assert_eq!(h.state().preview_active, 1);
        assert_eq!(
            h.state().history.project().sequence().in_point(),
            Some(Time(0))
        );
        let path = directory.path().join("palette-marks.jvid");
        crate::project_file::save(h.state().history.project(), &path).unwrap();
        assert_eq!(
            crate::project_file::load(&path).unwrap(),
            *h.state().history.project()
        );
        assert!(h.state_mut().history.undo());
        assert_eq!(h.state().history.project().sequence().in_point(), None);
        assert_eq!(
            h.state()
                .history
                .project()
                .asset(AssetId(1))
                .unwrap()
                .in_point,
            Some(Time(0))
        );
    }
}

#[cfg(test)]
mod settings_transfer_tests {
    use super::*;
    use jvid_core::history::Created;
    use jvid_core::model::{NewClip, TrackKind, Transform};
    use std::collections::BTreeMap;

    #[test]
    fn settings_transfer_actions_follow_panel_routing_and_undo_once() {
        let mut app = App::restore(None);
        app.editor_context = Some(egui::Context::default());
        let Created::Track(track) = app
            .history
            .apply(Command::AddTrack {
                kind: TrackKind::Video,
                name: "V1".into(),
            })
            .unwrap()
        else {
            panic!()
        };
        let Created::Asset(asset) = app
            .history
            .apply(Command::AddSolid {
                name: "Solid".into(),
                color: [1.0; 4],
            })
            .unwrap()
        else {
            panic!()
        };
        let ids = [0, 1].map(|index| {
            let Created::Clip(id) = app
                .history
                .apply(Command::AddClip {
                    track,
                    clip: NewClip {
                        asset,
                        start: Time(index * 100),
                        source_in: Time(0),
                        source_out: Time(100),
                        link: None,
                    },
                })
                .unwrap()
            else {
                panic!()
            };
            id
        });
        app.history
            .apply(Command::SetClipProps(vec![(
                ids[0],
                Transform {
                    position: [12.0, 34.0],
                    ..Transform::default()
                },
                BTreeMap::new(),
            )]))
            .unwrap();
        app.timeline.select_program_clip(ids[0]);
        app.focus_panel(Tab::Timeline);
        app.run_action("copy_settings", false);
        app.timeline.select_program_clip(ids[1]);
        app.focus_panel(Tab::Preview);
        app.preview_active = 0;
        assert!(
            !app.settings_transfer_applicability("paste_settings", false)
                .unwrap()
                .is_enabled()
        );
        let before = app.history.project().clone();
        app.run_action("paste_settings", false);
        assert_eq!(app.history.project(), &before);
        app.preview_active = 1;
        assert!(
            app.settings_transfer_applicability("paste_settings", false)
                .unwrap()
                .is_enabled()
        );
        app.run_action("paste_settings", false);
        assert_eq!(
            app.history
                .project()
                .sequence()
                .clip(ids[1])
                .unwrap()
                .1
                .transform
                .position,
            [12.0, 34.0]
        );
        assert!(app.history.undo());
        assert_eq!(app.history.project(), &before);
        app.focus_panel(Tab::Inspector);
        assert!(
            app.settings_transfer_applicability("paste_settings", false)
                .unwrap()
                .is_enabled()
        );
        app.focus_panel(Tab::Media);
        assert!(
            !app.settings_transfer_applicability("paste_settings", false)
                .unwrap()
                .is_enabled()
        );
        assert!(
            app.settings_transfer_applicability("paste_settings", true)
                .unwrap()
                .is_enabled()
        );
        let map = Keymap::from_toml(
            "copy_settings = \"Ctrl+Shift+F10\"\npaste_settings = \"Ctrl+Shift+F11\"",
        )
        .unwrap();
        assert_eq!(map.shortcut("copy_settings"), "Ctrl+Shift+F10");
        assert_eq!(map.shortcut("paste_settings"), "Ctrl+Shift+F11");
    }
    #[test]
    fn personal_presets_action_respects_source_program_routing_and_is_remappable() {
        let mut app = App::restore(None);
        app.editor_context = Some(egui::Context::default());
        let Created::Track(track) = app
            .history
            .apply(Command::AddTrack {
                kind: TrackKind::Video,
                name: "Video".into(),
            })
            .unwrap()
        else {
            panic!()
        };
        let Created::Asset(asset) = app
            .history
            .apply(Command::AddSolid {
                name: "Solid".into(),
                color: [1.0; 4],
            })
            .unwrap()
        else {
            panic!()
        };
        let Created::Clip(id) = app
            .history
            .apply(Command::AddClip {
                track,
                clip: NewClip {
                    asset,
                    start: Time(0),
                    source_in: Time(0),
                    source_out: Time(100),
                    link: None,
                },
            })
            .unwrap()
        else {
            panic!()
        };
        app.timeline.select_program_clip(id);
        app.history.mark_saved();
        let before = app.history.project().clone();
        app.focus_panel(Tab::Preview);
        app.preview_active = 0;
        assert!(
            !app.settings_transfer_applicability("personal_presets", false)
                .unwrap()
                .is_enabled()
        );
        app.run_action("personal_presets", false);
        assert_eq!(
            app.dock.find_active_focused().map(|(_, tab)| *tab),
            Some(Tab::Preview)
        );
        app.preview_active = 1;
        assert!(
            app.settings_transfer_applicability("personal_presets", false)
                .unwrap()
                .is_enabled()
        );
        app.run_action("personal_presets", false);
        assert_eq!(
            app.dock.find_active_focused().map(|(_, tab)| *tab),
            Some(Tab::Inspector)
        );
        assert_eq!(app.history.project(), &before);
        assert!(!app.history.is_dirty());
        let keymap = Keymap::from_toml("personal_presets = \"Ctrl+Shift+F9\"").unwrap();
        assert_eq!(keymap.shortcut("personal_presets"), "Ctrl+Shift+F9");
    }
}

#[cfg(test)]
mod workspace_tests {
    use super::*;
    use egui::{Key, Modifiers};
    use egui_kittest::Harness;

    #[test]
    fn workspace_layouts_and_save_dialog_fit_narrow_translated_windows() {
        if crate::test_util::isolate_locale() {
            return;
        }
        if !j_ui::test_support::gpu() {
            return;
        }
        let artifacts = std::env::var_os("JVID_A2_ARTIFACT_DIR").map(PathBuf::from);
        if let Some(dir) = &artifacts {
            std::fs::create_dir_all(dir).unwrap();
        }
        for (size, scale, language) in [([1280.0, 720.0], 1.0, "en"), ([960.0, 600.0], 1.5, "de")] {
            j_ui::i18n::set_language(language);
            let mut h = Harness::builder()
                .with_size(size)
                .with_pixels_per_point(scale)
                .wgpu()
                .build_eframe(|cc| App::new(cc, &Default::default()));
            h.run();
            h.state_mut().on_welcome = false;
            for id in ["workspace_editing", "workspace_captions", "workspace_audio"] {
                h.state_mut().run_action(id, false);
                h.run();
                let bounds = h.ctx.content_rect().expand(1.0);
                for (_, leaf) in h.state().dock.iter_leaves() {
                    assert!(
                        bounds.contains_rect(leaf.rect),
                        "{id}: {:?} outside {bounds:?}",
                        leaf.rect
                    );
                    assert!(leaf.rect.is_finite());
                }
                if let Some(dir) = &artifacts {
                    h.render()
                        .unwrap()
                        .save(dir.join(format!(
                            "{id}_{}x{}_{scale}x_{language}.png",
                            size[0], size[1]
                        )))
                        .unwrap();
                }
            }
            h.state_mut().focus_panel(Tab::Inspector);
            h.state_mut().run_action("maximize_panel", false);
            h.run();
            if let Some(dir) = &artifacts {
                h.render()
                    .unwrap()
                    .save(dir.join(format!("workspace_maximize_{language}.png")))
                    .unwrap();
            }
            h.state_mut().run_action("workspace_save", false);
            h.run_steps(2);
            let modal = h
                .ctx
                .memory(|m| m.area_rect(egui::Id::new("workspace_name")))
                .unwrap();
            assert!(h.ctx.content_rect().contains_rect(modal), "{modal:?}");
            if let Some(dir) = &artifacts {
                h.render()
                    .unwrap()
                    .save(dir.join(format!("workspace_save_{language}.png")))
                    .unwrap();
            }
            h.event(egui::Event::Text("Personal".into()));
            h.key_press(Key::Enter);
            h.run_steps(2);
            assert!(!h.state().workspaces.is_open());
            assert_eq!(h.state().workspaces.personal[0].name, "Personal");
            assert_eq!(
                h.state().workspaces.personal[0]
                    .layout
                    .restore(Panels::default())
                    .iter_all_tabs()
                    .count(),
                4
            );
        }
        j_ui::i18n::set_language("en");
    }

    #[test]
    fn workspace_changes_preserve_content_history_panel_state_cache_and_live_jobs() {
        let mut app = App::restore(None);
        app.on_welcome = false;
        app.history
            .apply(Command::AddSolid {
                name: "Keep".into(),
                color: [1.0; 4],
            })
            .unwrap();
        let project = app.history.project().clone();
        let session = app.project_session;
        app.transcript.query = "keep this search".into();
        app.bin.selected = Some(AssetId(1));
        app.preview_active = 0;
        let store = app.transcript.cache.store.clone();
        let (release, waiting) = std::sync::mpsc::channel();
        let job = app.exports.submit(
            "workspace-job",
            jvid_jobs::Priority::Interactive,
            move |_| {
                let _ = waiting.recv_timeout(std::time::Duration::from_secs(10));
            },
        );
        let (_results, receiver) = std::sync::mpsc::channel();
        assert!(app.queue.push(
            "workspace-export.mp4".into(),
            "Test".into(),
            Time(1),
            (job.clone(), receiver)
        ));
        for id in [
            "workspace_captions",
            "maximize_panel",
            "maximize_panel",
            "workspace_audio",
            "reset_layout",
            "workspace_editing",
        ] {
            app.run_action(id, false);
            assert_eq!(app.history.project(), &project);
            assert_eq!(app.transcript.query, "keep this search");
            assert!(std::sync::Arc::ptr_eq(&store, &app.transcript.cache.store));
            assert!(std::sync::Arc::ptr_eq(&store, &app.subtitles.store));
            assert_eq!(app.bin.selected, Some(AssetId(1)));
            assert_eq!(app.preview_active, 0);
            assert_eq!(app.project_session, session);
            assert!(!job.is_cancelled());
            assert!(!job.is_finished());
            assert_eq!(app.queue.pending(), 1);
        }
        app.show_panel(Tab::Transcript);
        assert_eq!(app.transcript.query, "keep this search");
        release.send(()).unwrap();
        app.history.undo();
        assert!(app.history.project().assets().is_empty());
        app.history.redo();
        assert_eq!(app.history.project(), &project);
    }

    #[test]
    fn remapped_maximize_and_focus_restore_use_shared_dispatch_and_dialogs_own_input() {
        let mut h = Harness::builder()
            .with_size([960.0, 600.0])
            .build_eframe(|cc| App::new(cc, &Default::default()));
        h.run();
        h.state_mut().on_welcome = false;
        h.state_mut().keymap = Keymap::from_toml("maximize_panel = \"Ctrl+Shift+F8\"").unwrap();
        h.state_mut().focus_panel(Tab::Inspector);
        h.run();
        h.key_press_modifiers(Modifiers::COMMAND | Modifiers::SHIFT, Key::F8);
        h.run();
        assert!(h.state().workspaces.is_maximized());
        assert_eq!(h.state().dock.iter_all_tabs().count(), 1);
        h.key_press_modifiers(Modifiers::COMMAND | Modifiers::SHIFT, Key::F8);
        h.run();
        assert!(!h.state().workspaces.is_maximized());
        assert_eq!(
            h.state_mut()
                .dock
                .find_active_focused()
                .map(|(_, tab)| *tab),
            Some(Tab::Inspector)
        );
        h.state_mut().run_action("workspace_save", false);
        h.run_steps(2);
        assert!(h.state().workspaces.is_open());
        h.key_press_modifiers(Modifiers::COMMAND | Modifiers::SHIFT, Key::F8);
        h.run();
        assert!(!h.state().workspaces.is_maximized());
        h.key_press(Key::Escape);
        h.run_steps(2);
        assert!(!h.state().workspaces.is_open());
        h.state_mut().keymap = Keymap::from_toml("maximize_panel = \"\"").unwrap();
        h.key_press_modifiers(Modifiers::COMMAND | Modifiers::SHIFT, Key::F10);
        h.run();
        assert!(!h.state().workspaces.is_maximized());
    }

    #[test]
    fn focus_or_open_while_maximized_restores_full_layout_without_losing_optional_panels() {
        let mut app = App::restore(None);
        app.on_welcome = false;
        app.show_panel(Tab::Transcript);
        app.run_action("maximize_panel", false);
        app.run_action("focus_source", false);
        assert!(!app.workspaces.is_maximized());
        assert_eq!(app.dock.iter_all_tabs().count(), 5);
        assert_eq!(app.preview_active, 0);
        app.run_action("maximize_panel", false);
        app.show_queue();
        assert!(!app.workspaces.is_maximized());
        assert_eq!(app.dock.iter_all_tabs().count(), 6);
        assert_eq!(
            app.dock.find_active_focused().map(|(_, tab)| *tab),
            Some(Tab::RenderQueue)
        );
    }
}

#[cfg(test)]
mod caption_tests {
    use super::*;
    use egui::{Key, Modifiers};
    use egui_kittest::Harness;

    #[test]
    fn remapped_caption_panel_opens_once_and_layout_restore_keeps_closed_state() {
        let mut h = Harness::builder()
            .with_size([960.0, 600.0])
            .build_eframe(|cc| App::new(cc, &Default::default()));
        h.run();
        h.state_mut().on_welcome = false;
        h.state_mut().keymap = Keymap::from_toml("show_captions = \"Ctrl+Alt+F9\"").unwrap();
        let before = h.state().history.project().clone();
        for _ in 0..2 {
            h.key_press_modifiers(Modifiers::COMMAND | Modifiers::ALT, Key::F9);
            h.run();
            assert_eq!(
                h.state()
                    .dock
                    .iter_all_tabs()
                    .filter(|(_, tab)| **tab == Tab::Captions)
                    .count(),
                1
            );
        }
        let mut restored = crate::workspaces::Snapshot::capture(&h.state().dock, Panels::default())
            .restore(Panels::default());
        assert_eq!(
            restored.find_active_focused().map(|(_, tab)| *tab),
            Some(Tab::Captions)
        );
        h.state_mut().close_panel(Tab::Captions);
        h.run();
        let closed = crate::workspaces::Snapshot::capture(&h.state().dock, Panels::default())
            .restore(Panels::default());
        assert!(closed.find_tab(&Tab::Captions).is_none());
        assert_eq!(closed.iter_all_tabs().count(), 4);
        assert_eq!(h.state().history.project(), &before);
        assert!(!h.state().history.can_undo());
        for (tab, name) in [
            (Tab::Media, "Media"),
            (Tab::Preview, "Preview"),
            (Tab::Inspector, "Inspector"),
            (Tab::Timeline, "Timeline"),
            (Tab::RenderQueue, "RenderQueue"),
            (Tab::Transcript, "Transcript"),
        ] {
            assert_eq!(
                toml::to_string(&std::collections::BTreeMap::from([("tab", tab)])).unwrap(),
                format!("tab = \"{name}\"\n")
            );
        }
    }
}

#[cfg(test)]
mod frame_export_applicability_tests {
    use super::*;

    #[test]
    fn export_frame_requires_sequence_content_without_requiring_a_source_frame() {
        let mut app = App::restore(None);
        assert_eq!(
            app.action_applicability("export_frame", false),
            Applicability::Disabled("preview.no_frame")
        );
        // Disabled dispatch must return before opening a native Save dialog.
        app.run_action("export_frame", false);
        app.history
            .apply(Command::AddSolid {
                name: "Frame".into(),
                color: [1.0; 4],
            })
            .unwrap();
        let asset = app.history.project().assets()[0].id;
        let placement = app
            .history
            .project()
            .placement(asset, Time(0), false, None, false)
            .unwrap();
        app.history.apply(Command::Place(placement)).unwrap();
        app.run_action("focus_program", false);
        assert!(app.preview.source_asset().is_none());
        assert_eq!(
            app.action_applicability("export_frame", false),
            Applicability::Enabled
        );
        assert_eq!(
            app.action_applicability("export_frame", true),
            Applicability::Enabled
        );
    }
}

#[cfg(test)]
#[test]
fn annotation_actions_preserve_focus_routing_and_live_bindings() {
    let mut app = App::restore(None);
    assert!(!app.annotation_applicability(true).is_enabled());
    app.on_welcome = false;
    for focus in ["focus_media", "focus_source"] {
        app.run_action(focus, false);
        assert!(!app.annotation_applicability(false).is_enabled());
        assert!(app.annotation_applicability(false).reason().is_some());
        app.run_action("add_arrow", false);
        assert!(app.history.project().assets().is_empty());
    }
    app.run_action("focus_program", false);
    app.timeline.action("text_tool", app.history.project());
    let before = app.history.project().clone();
    app.run_action("add_arrow", false);
    assert_eq!(app.timeline.tool(), crate::timeline::Tool::Selection);
    assert_eq!(app.timeline.selected().len(), 1);
    assert_eq!(app.preview_active, 1);
    app.history.undo();
    assert_eq!(app.history.project(), &before);
    app.run_action("focus_source", false);
    app.run_action("add_rectangle", true);
    assert_eq!(app.preview_active, 1);
    assert_eq!(
        app.history.project().assets()[0]
            .annotation
            .as_ref()
            .unwrap()
            .kind,
        jvid_core::annotations::AnnotationKind::Rectangle
    );
    app.keymap = Keymap::from_toml("add_arrow = \"Alt+F8\"\n").unwrap();
    assert_eq!(app.keymap.label("add_arrow").1, "Alt+F8");
}
