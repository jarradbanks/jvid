//! The media bin: Media, Text and Effects tabs; a searchable, sortable grid or list
//! of the project's assets with rename and remove.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use crate::editor::panel::Panel;
use crate::editor::tokens::{color, radius, size, space};
use egui::{
    Align2, CornerRadius, Key, Rect, Sense, StrokeKind, TextureHandle, Ui, UiBuilder, Vec2, pos2,
    vec2,
};
use j_ui::theme::{self, icon};
use j_ui::tokens::size::CONTROL;
use j_ui::widgets::{Button, ButtonKind, Dropdown, TextInput, fit_text};
use jvid_core::history::Command;
use jvid_core::model::{AssetId, MediaAsset, Project, Text};
use jvid_core::time::FLICKS_PER_SECOND;
use jvid_jobs::Pool;
use jvid_media::proxy::Proxies;
use jvid_media::thumbnails::Cache;
use jvid_media::waveforms;

use crate::i18n::{tr, trn, verbatim};
use crate::preview::Preview;

#[cfg(test)]
pub(crate) mod filmstrip_tests;
pub(crate) mod filmstrips;
pub(crate) mod library;
#[cfg(test)]
mod selection_tests;
use filmstrips::{FilmstripRequests, Filmstrips};

/// The bin's tabs, in order.
fn tabs() -> [&'static str; 4] {
    [
        tr!("panel.media"),
        tr!("bin.effects"),
        tr!("bin.text"),
        tr!("bin.scopes"),
    ]
}

/// Sort orders by index: added, name, duration.
fn sorts() -> [&'static str; 3] {
    [
        tr!("bin.sort_added"),
        tr!("bin.sort_name"),
        tr!("bin.sort_duration"),
    ]
}
/// Grid tiles shrink to this width before a column drops.
const TILE_MIN: f32 = 120.0;
const ROW: f32 = 24.0;

/// The disk caches and job pool shared by the media bin and the timeline, built once at startup.
pub struct Caches {
    pub thumbs: Arc<Cache>,
    /// Shares the thumbnails' directory, so one eviction keeps both under the cap.
    pub peaks: Arc<waveforms::Cache>,
    pub jobs: Pool,
    pub proxies: Arc<Proxies>,
    /// Where the Transcript panel keeps whole files' transcripts.
    pub transcripts: PathBuf,
    pub(crate) filmstrips: Filmstrips,
}

impl Caches {
    pub fn new(s: &jvid_core::settings::Settings) -> Arc<Self> {
        let dir = s
            .cache_dir
            .clone()
            .or_else(jvid_paths::cache_dir)
            .unwrap_or_else(std::env::temp_dir);
        // shortcut: proxies aren't under the cache cap; evict them too if disk use complains.
        let proxies = Arc::new(Proxies::new(dir.join("proxies")));
        let transcripts = dir.join("transcripts");
        let dir = dir.join("thumbnails");
        let cap = s.cache_max_mb << 20;
        Arc::new(Self {
            thumbs: Arc::new(Cache::new(dir.clone(), cap)),
            peaks: Arc::new(waveforms::Cache::new(dir, cap)),
            jobs: Pool::new(2),
            proxies,
            transcripts,
            filmstrips: Filmstrips::default(),
        })
    }
}

#[derive(Default)]
pub struct MediaBin {
    pub tab: usize,
    pub list: bool,
    pub query: String,
    /// Index into [`sorts`].
    pub sort: usize,
    library: library::LibraryView,
    /// Current combined-filter order; selection and removal use the same visible results.
    visible_ids: Option<Vec<AssetId>>,
    pub selected: Option<AssetId>,
    /// All selected assets in the current visible view; `selected` is the inspector target.
    selected_ids: HashSet<AssetId>,
    selection_anchor: Option<AssetId>,
    /// The asset being renamed and its name stem typed so far; the extension stays.
    pub renaming: Option<(AssetId, String)>,
    /// Where the rename field was drawn last frame; a press outside it commits.
    rename_field: Option<Rect>,
    /// The asset whose hover remove button holds keyboard focus, so it stays shown.
    remove_focus: Option<AssetId>,
    /// An in-use asset waiting on the remove warning.
    pub confirm_remove: Option<AssetId>,
    /// The whole selection captured when the aggregate warning opened.
    pending_remove: Vec<AssetId>,
    /// A Text preset was dragged when the project had this many assets; the next asset
    /// continues that drag into the timeline.
    new_text: Option<usize>,
    /// Scroll the Media tab to this asset next time it draws.
    reveal: Option<AssetId>,
    /// The Effects tab's search text.
    pub fx_query: String,
    /// The effect last clicked in the Effects tab, by file stem.
    pub fx_selected: Option<String>,
    /// The user effect showing the inline delete confirm.
    pub fx_confirm_delete: Option<String>,
    /// The Effects tab shows tiles instead of rows.
    pub fx_grid: bool,
    /// Video clips are selected for Apply to add to; set by the app each frame.
    pub fx_apply: bool,
    thumbs: Thumbs,
    /// The Text tab's tiles as drawn, by preset; see [`MediaBin::text_thumbs`].
    text_tiles: [Option<egui::TextureId>; 3],
    /// The thumbnail frame generation, project size and presets they were drawn from.
    text_drawn: Option<(u64, (u32, u32), [Text; 3])>,
    /// A bundled fixture family for deterministic thumbnail pixels across test hosts.
    #[cfg(test)]
    pub text_snapshot_family: Option<&'static str>,
}

/// What the bin asked the app to do this frame.
#[derive(Default)]
pub struct BinResponse {
    pub import: bool,
    pub command: Option<Command>,
    /// A clicked preset creates a clip at the playhead; dragging still creates a bin asset.
    pub text_clip: Option<(String, Text)>,
    /// The offline asset the user asked to relink.
    pub relink: Option<AssetId>,
    /// Double-clicked: open in the Source tab.
    pub open: Option<AssetId>,
    /// Add this effect (by file stem) to the selected clips.
    pub apply_effect: Option<String>,
    /// The Effects or Text tab opened, so their thumbnails want a fresh frame.
    pub thumbs: bool,
}

/// A bottom bar like the Media tab's: a wide button, then a `side_w` one at the right.
/// Returns the bar's rects and the rect left above it.
fn bottom_bar(rect: Rect, side_w: f32) -> (Rect, Rect, Rect) {
    let bar = Rect::from_min_max(pos2(rect.left(), rect.bottom() - CONTROL), rect.max);
    let above = rect.with_max_y(bar.top() - space::S8);
    let (wide, side) = bar.split_left_right_at_x(bar.right() - side_w - space::S4);
    (wide, side.with_min_x(side.right() - side_w), above)
}

/// The assets matching `query` (case-insensitive, by name) in `sort` order.
pub fn visible<'a>(assets: &'a [MediaAsset], query: &str, sort: usize) -> Vec<&'a MediaAsset> {
    let q = query.trim().to_lowercase();
    let mut v: Vec<_> = assets
        .iter()
        .filter(|a| !a.generated_caption)
        .filter(|a| a.display_name().to_lowercase().contains(&q))
        .collect();
    sort_assets(&mut v, sort);
    v
}

fn sort_assets(v: &mut Vec<&MediaAsset>, sort: usize) {
    match sort {
        1 => v.sort_by_cached_key(|a| a.display_name().to_lowercase()),
        2 => v.sort_by_key(|a| std::cmp::Reverse(a.probe.as_ref().map(|p| p.duration))),
        _ => {}
    }
}

/// `m:ss`, or `h:mm:ss` from an hour, as in the prototype's badges.
pub fn duration_label(asset: &MediaAsset) -> Option<String> {
    let flicks = asset.probe.as_ref()?.duration.0;
    if flicks <= 0 {
        return None;
    }
    let s = flicks / FLICKS_PER_SECOND;
    // Sound effects are often under a second; flooring them read as 0:00.
    if s == 0 {
        let tenths = (flicks * 10 / FLICKS_PER_SECOND).max(1);
        return Some(format!("0:00.{tenths}"));
    }
    let (h, m, s) = (s / 3600, s / 60 % 60, s % 60);
    Some(if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m}:{s:02}")
    })
}

/// `name` split before its extension: `("clip", ".mkv")`. Dotfiles have no extension.
fn split_ext(name: &str) -> (&str, &str) {
    match name.rfind('.') {
        Some(i) if i > 0 => name.split_at(i),
        _ => (name, ""),
    }
}

/// PQ or HLG video, which previews tone-mapped.
fn is_hdr(asset: &MediaAsset) -> bool {
    asset.probe.as_ref().is_some_and(|p| p.hdr().is_some())
}

fn is_audio(asset: &MediaAsset) -> bool {
    asset
        .probe
        .as_ref()
        .is_some_and(|p| p.width.is_none() && p.audio_streams > 0)
}

impl MediaBin {
    /// Keeps layout choices and reusable caches while forgetting project asset identities.
    pub fn reset_session(&mut self) {
        *self = Self {
            tab: self.tab,
            list: self.list,
            sort: self.sort,
            fx_grid: self.fx_grid,
            thumbs: Thumbs {
                cache: self.thumbs.cache.clone(),
                ..Default::default()
            },
            ..Default::default()
        };
    }

    pub fn new(caches: Arc<Caches>) -> Self {
        let mut bin = Self::default();
        bin.thumbs.cache = Some(caches);
        bin
    }

    /// Redraws the Text tab's tiles while it's open, when the thumbnail frame, project size or
    /// presets (the UI language) changed since they were drawn.
    pub fn text_thumbs(&mut self, preview: &Preview, project: &Project) {
        if self.tab != 2 {
            return;
        }
        let Some((_, generation)) = preview.thumb_frame() else {
            return;
        };
        let s = project.settings();
        let texts = presets().map(|(.., t)| t);
        #[cfg(test)]
        let texts = texts.map(|mut text| {
            if let Some(family) = self.text_snapshot_family {
                text.family = family.into();
                // The fixture bundles regular 400 and semibold 600 faces.
                text.weight = text.weight.min(600);
            }
            text
        });
        let key = (generation, (s.width, s.height), texts);
        if self.text_drawn.as_ref() == Some(&key) {
            return;
        }
        for (id, text) in self.text_tiles.iter_mut().zip(&key.2) {
            *id = preview.draw_thumb(*id, |t, d, q| t.text(d, q, text, key.1));
        }
        self.text_drawn = Some(key);
    }

    #[cfg(test)]
    pub fn show(
        &mut self,
        ui: &mut Ui,
        project: &Project,
        focused: bool,
        importing: bool,
        missing: &HashSet<PathBuf>,
    ) -> BinResponse {
        self.show_inner(ui, project, focused, importing, missing, false)
    }

    pub(crate) fn show_docked(
        &mut self,
        ui: &mut Ui,
        project: &Project,
        focused: bool,
        importing: bool,
        missing: &HashSet<PathBuf>,
    ) -> BinResponse {
        self.show_inner(ui, project, focused, importing, missing, true)
    }

    #[allow(clippy::too_many_arguments)]
    fn show_inner(
        &mut self,
        ui: &mut Ui,
        project: &Project,
        focused: bool,
        importing: bool,
        missing: &HashSet<PathBuf>,
        docked: bool,
    ) -> BinResponse {
        self.thumbs
            .strip_requests
            .on_focus(ui.ctx(), self.thumbs.cache.as_deref());
        let mut out = BinResponse::default();
        if let Some(n) = self.new_text
            && let Some(a) = project.assets().get(n)
        {
            self.new_text = None;
            self.select_only(a.id);
            // Hand the drag over to the new asset so the timeline places it on drop.
            egui::DragAndDrop::set_payload(ui.ctx(), a.id);
        }
        // The new tab shows next frame; the click already repaints.
        let mut tab = self.tab;
        Panel::tabbed(&tabs(), &mut tab)
            .embedded(docked)
            .wide(true)
            .focused(focused)
            .show(ui, |ui| match self.tab {
                0 => self.media(ui, project, focused, importing, missing, &mut out),
                1 => self.effects_tab(ui, &mut out),
                2 => {
                    crate::app::tutorial::anchor(ui.ctx(), "bin.titles", ui.max_rect());
                    if text_presets(ui, &self.text_tiles, &mut out) {
                        self.new_text = Some(project.assets().len());
                    }
                }
                _ => crate::scopes::show(ui),
            });
        out.thumbs = tab != self.tab && matches!(tab, 1 | 2);
        self.tab = tab;
        if let Some(id) = self.confirm_remove {
            out.command = out.command.or(self.remove_warning(ui, project, id));
        }
        self.delete_dialog(ui, project, &mut out);
        out
    }

    fn media(
        &mut self,
        ui: &mut Ui,
        project: &Project,
        focused: bool,
        importing: bool,
        missing: &HashSet<PathBuf>,
        out: &mut BinResponse,
    ) {
        // Import stays pinned below the list, shown even when the bin is empty.
        // The selection action shares the existing footer, so selecting a second asset
        // never moves the tiles/rows under the pointer (including double-clicks and drags).
        let removing = self.selected_ids.len() > 1;
        let labels = [tr!("bin.add_solid"), tr!("bin.remove_selected")];
        let solid_label = labels[usize::from(removing)];
        let rect = crate::editor::soft(ui, |ui| {
            let text_width = |label: &str| {
                ui.painter()
                    .layout_no_wrap(label.into(), theme::body_strong(), color::ink())
                    .size()
                    .x
            };
            let pad = 2.0 * (space::button_pad() + 1.0);
            let button_width = |label| (pad + text_width(label)).ceil().max(88.0);
            let bounds = ui.max_rect();
            let stack = labels
                .map(button_width)
                .into_iter()
                .any(|width| width + CONTROL + space::S4 > bounds.width());
            let (bar, solid_bar, rect) = if stack {
                let solid = bounds.with_min_y(bounds.bottom() - CONTROL);
                let import = solid.translate(vec2(0.0, -CONTROL - space::S4));
                (import, solid, bounds.with_max_y(import.top() - space::S8))
            } else {
                bottom_bar(bounds, button_width(solid_label))
            };
            let import_label = tr!("action.import");
            let import_width = text_width(import_label) + size::icon() + space::S8 + pad;
            let import = if import_width.ceil() > bar.width() {
                Button::icon(icon::PLUS, import_label).kind(ButtonKind::Secondary)
            } else {
                Button::secondary(import_label).with_icon(icon::PLUS)
            };
            let import = ui
                .put(bar, import.width(bar.width().floor()))
                .on_hover_text(import_label);
            crate::app::tutorial::anchor(ui.ctx(), "media.import", import.rect);
            out.import |= import.clicked();
            let solid = Button::secondary(solid_label).width(solid_bar.width().floor());
            if ui.put(solid_bar, solid).clicked() {
                out.command = if removing {
                    self.remove_selected(project)
                } else {
                    Some(Command::AddSolid {
                        name: tr!("bin.solid_name").into(),
                        color: [0.0, 0.0, 0.0, 1.0],
                    })
                };
            }
            rect
        });
        ui.scope_builder(UiBuilder::new().max_rect(rect), |ui| {
            ui.spacing_mut().item_spacing = vec2(space::S4, space::S8);
            crate::editor::soft(ui, |ui| {
                ui.spacing_mut().item_spacing = vec2(space::S4, space::S8);
                ui.horizontal(|ui| {
                    let fields = rect.width() - 2.0 * CONTROL - 3.0 * space::S4;
                    let sort_w = (fields - 48.0).min(96.0);
                    let width = fields - sort_w;
                    let label = j_ui::tr!(j_ui::i18n::CATALOG, "input.search");
                    let text =
                        ui.painter()
                            .layout_no_wrap(label.into(), theme::body(), color::ink());
                    let hint_width =
                        text.size().x + size::icon() + space::S8 + 2.0 * (space::field_pad() + 1.0);
                    let hint = if hint_width <= width { label } else { "" };
                    let search = ui
                        .add(TextInput::search(&mut self.query).width(width).hint(hint))
                        .on_hover_text(label);
                    ui.ctx()
                        .accesskit_node_builder(search.id, |node| node.set_label(label));
                    ui.add(Dropdown::new(&mut self.sort, &sorts()).width(sort_w));
                    view_toggle(ui, &mut self.list);
                });
                self.library_controls(ui, project, out);
            });

            let assets = self
                .library
                .visible(project, &self.query, self.sort, missing);
            let ids: Vec<_> = assets.iter().map(|a| a.id).collect();
            self.visible_ids = Some(ids.clone());
            self.retain_visible(&ids);
            let bins = self.library.tiles(project, &self.query);
            if assets.is_empty() && bins.is_empty() {
                if importing {
                    ui.label(egui::RichText::new(tr!("bin.importing")).color(color::ink_3()));
                } else if !self.query.trim().is_empty() || self.library.active() {
                    let organized = self.library.active();
                    if j_ui::empty_state::EmptyState::new(
                        icon::SEARCH,
                        if organized {
                            tr!("bin.no_results")
                        } else {
                            tr!("empty.search_media")
                        },
                        if organized {
                            tr!("bin.no_results_help")
                        } else {
                            tr!("empty.search_help")
                        },
                    )
                    .action(if organized {
                        tr!("bin.reset_view")
                    } else {
                        tr!("empty.clear_search")
                    })
                    .show(ui)
                    .action
                    .is_some_and(|r| r.clicked())
                    {
                        self.query.clear();
                        let keymap = self.library.keymap.clone();
                        self.library = library::LibraryView::default();
                        self.library.keymap = keymap;
                    }
                } else {
                    let empty = j_ui::empty_state::EmptyState::new(
                        icon::FOLDER,
                        tr!("empty.media"),
                        tr!("bin.empty"),
                    )
                    .primary_action(tr!("empty.import_media"));
                    out.import |= crate::editor::soft(ui, |ui| empty.show(ui))
                        .action
                        .is_some_and(|r| r.clicked());
                }
                return;
            }
            let gap = space::S8;
            let w = ui.available_width();
            let cols = if self.list {
                1
            } else {
                ((w + gap) / (TILE_MIN + gap)).floor().max(1.0) as usize
            };
            let tile_w = (w - gap * (cols as f32 - 1.0)) / cols as f32;
            let row_h = if self.list {
                ROW
            } else {
                tile_w * 9.0 / 16.0 + ROW
            };
            // No 64px minimum: in a short panel the grid scrolls in what's left rather than
            // spilling over the pinned Import bar.
            let mut scroll = egui::ScrollArea::vertical()
                .auto_shrink(false)
                .min_scrolled_height(0.0);
            // Virtual rows still honor Reveal without waiting for an off-screen widget.
            if let Some(index) = self.reveal.and_then(|id| ids.iter().position(|a| *a == id)) {
                let index = index + bins.len();
                scroll = scroll.vertical_scroll_offset((index / cols) as f32 * (row_h + space::S8));
            }
            // Bin tiles come first and share the media's grid, rows and virtual scrolling.
            let count = bins.len() + assets.len();
            let item =
                |this: &mut Self, ui: &mut Ui, i: usize, size: Vec2, out: &mut BinResponse| {
                    if let Some(&tile) = bins.get(i) {
                        ui.push_id(tile, |ui| {
                            let r = ui.allocate_response(size, Sense::click());
                            this.bin_tile(ui, r, tile, project, out);
                        });
                        return;
                    }
                    let a = assets[i - bins.len()];
                    ui.push_id(a.id, |ui| {
                        let r = ui.allocate_response(size, Sense::click_and_drag());
                        let item = crate::app::tutorial::Item::Asset(a.id);
                        crate::app::tutorial::item_anchor(ui.ctx(), "asset", item, r.rect);
                        let offline = missing.contains(&a.path);
                        if this.list {
                            this.row(ui, r, a, project, offline, out);
                        } else {
                            this.tile(ui, r, a, project, offline, out);
                        }
                    });
                };
            scroll.show_rows(ui, row_h, count.div_ceil(cols), |ui, rows| {
                if self.list {
                    for i in rows {
                        item(self, ui, i, vec2(ui.available_width(), ROW), out);
                    }
                } else {
                    let tile = vec2(tile_w, row_h);
                    for row in rows {
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = gap;
                            for i in row * cols..((row + 1) * cols).min(count) {
                                item(self, ui, i, tile, out);
                            }
                        });
                    }
                }
            });
            // Search and inline rename keep their own editing keys. Dock focus, rather than
            // the retained selection, decides whether Media owns these shortcuts.
            if focused
                && !ui.ctx().text_edit_focused()
                && self.renaming.is_none()
                && !self.library_naming()
                && !self.library_modal_open()
                && self.confirm_remove.is_none()
                && ui.ctx().memory(|m| m.top_modal_layer().is_none())
            {
                if self.library.keymap.consume(ui.ctx(), "select_all") {
                    self.selected_ids = ids.iter().copied().collect();
                    self.selected = ids.last().copied();
                    self.selection_anchor = ids.first().copied();
                }
                if self.library.keymap.consume(ui.ctx(), "delete") {
                    out.command = self.remove_selected(project);
                }
            }
            if importing {
                ui.label(egui::RichText::new(tr!("bin.importing")).color(color::ink_3()));
            }
        });
        self.finish_rename(ui, project, out);
        self.finish_naming(ui, project, out);
        self.drag_preview(ui, project, missing);
    }

    /// The dragged asset's poster and name, following the pointer above every panel.
    fn drag_preview(&mut self, ui: &Ui, project: &Project, missing: &HashSet<PathBuf>) {
        let Some(id) = egui::DragAndDrop::payload::<AssetId>(ui.ctx()) else {
            return;
        };
        let (Some(a), Some(p)) = (project.asset(*id), ui.ctx().pointer_latest_pos()) else {
            return;
        };
        egui::Area::new(egui::Id::new("bin_drag_preview"))
            .order(egui::Order::Tooltip)
            .fixed_pos(p + vec2(space::S12, space::S12))
            .interactable(false)
            .show(ui.ctx(), |ui| {
                ui.multiply_opacity(0.8);
                let w = 80.0;
                let (thumb, _) = ui.allocate_exact_size(vec2(w, w * 9.0 / 16.0), Sense::hover());
                self.thumbs
                    .paint(ui, thumb, a, missing.contains(&a.path), None);
                let name = Rect::from_min_size(thumb.left_bottom(), vec2(w, ROW));
                ui.allocate_rect(name, Sense::hover());
                self.name(ui, name, a, color::ink());
            });
    }

    fn tile(
        &mut self,
        ui: &mut Ui,
        r: egui::Response,
        a: &MediaAsset,
        project: &Project,
        offline: bool,
        out: &mut BinResponse,
    ) {
        let thumb = Rect::from_min_size(
            r.rect.min,
            vec2(r.rect.width(), r.rect.width() * 9.0 / 16.0),
        );
        let corner = CornerRadius::same(radius::CONTROL);
        let p = ui.painter();
        let skim = ui
            .ctx()
            .pointer_hover_pos()
            .filter(|p| !offline && thumb.contains(*p))
            .map(|p| (p.x - thumb.left()) / thumb.width());
        self.thumbs.paint(ui, thumb, a, offline, skim);
        // Duration bottom right, HDR bottom left, 2px inside the thumbnail.
        let badge = |text: String, left: bool| {
            let galley = p.layout_no_wrap(text, theme::small(), color::ink());
            let size = galley.size() + vec2(space::S8, space::S4);
            let x = if left {
                thumb.left() + 2.0
            } else {
                thumb.right() - 2.0 - size.x
            };
            let badge = Rect::from_min_size(pos2(x, thumb.bottom() - 2.0 - size.y), size);
            p.rect_filled(
                badge,
                CornerRadius::same(radius::SMALL),
                color::ground().gamma_multiply(0.8),
            );
            p.galley(
                badge.min + vec2(space::S4, space::S4 / 2.0),
                galley,
                color::ink(),
            );
        };
        if let Some(d) = duration_label(a) {
            badge(d, false);
        }
        if is_hdr(a) {
            badge(verbatim("HDR").into(), true);
        }
        let show_remove = self.shows_remove(ui, &r, a);
        if show_remove {
            let btn = Rect::from_min_size(
                pos2(
                    thumb.right() - size::CONTROL - space::S4,
                    thumb.top() + space::S4,
                ),
                vec2(size::CONTROL, size::CONTROL),
            );
            p.rect_filled(
                btn,
                CornerRadius::same(radius::CONTROL),
                color::ground().gamma_multiply(0.8),
            );
        }
        let selected = self.selected_ids.contains(&a.id);
        if selected {
            p.rect_stroke(
                thumb,
                corner,
                egui::Stroke::new(2.0, color::light_blue()),
                StrokeKind::Inside,
            );
        } else if r.hovered() {
            p.rect_stroke(
                thumb,
                corner,
                egui::Stroke::new(1.0, color::border_strong()),
                StrokeKind::Inside,
            );
        }
        if offline {
            p.text(
                thumb.center() + vec2(0.0, space::S12),
                Align2::CENTER_TOP,
                tr!("bin.offline"),
                theme::small(),
                color::ink_2(),
            );
        }
        let name = Rect::from_x_y_ranges(r.rect.x_range(), thumb.bottom()..=r.rect.bottom());
        self.name(ui, name, a, color::ink_2());
        if show_remove {
            let btn = pos2(
                thumb.right() - size::CONTROL - space::S4,
                thumb.top() + space::S4,
            );
            self.remove_button(ui, btn, a, project, out);
        }
        self.interact(r, a, project, offline, out);
    }

    fn row(
        &mut self,
        ui: &mut Ui,
        r: egui::Response,
        a: &MediaAsset,
        project: &Project,
        offline: bool,
        out: &mut BinResponse,
    ) {
        let p = ui.painter();
        let corner = CornerRadius::same(radius::CONTROL);
        if self.selected_ids.contains(&a.id) {
            p.rect_filled(r.rect, corner, color::blue().gamma_multiply(0.2));
        } else if r.hovered() {
            p.rect_filled(r.rect, corner, color::raised());
        }
        // The type badge: one of the clip colours, the only place they show in the bin.
        let kind = if is_audio(a) {
            color::CLIP_GREEN
        } else {
            color::CLIP_VIOLET
        };
        // Inset like the search field's text, so the dot clears the panel edge.
        let badge = Rect::from_min_size(
            pos2(r.rect.left() + space::S8, r.rect.center().y - 4.0),
            vec2(8.0, 8.0),
        );
        p.rect_filled(badge, CornerRadius::same(2), kind);
        let thumb = Rect::from_min_size(
            pos2(badge.right() + space::S8, r.rect.top() + 2.0),
            vec2((ROW - 4.0) * 16.0 / 9.0, ROW - 4.0),
        );
        self.thumbs.paint(ui, thumb, a, offline, None);
        let show_remove = self.shows_remove(ui, &r, a);
        let mut right = r.rect.right() - space::S8;
        if show_remove {
            right = r.rect.right() - size::CONTROL - space::S4;
        }
        let hdr = is_hdr(a).then(|| verbatim("HDR").to_string());
        for d in duration_label(a).into_iter().chain(hdr) {
            let g = p.layout_no_wrap(d, theme::body(), color::ink_3());
            right -= g.size().x;
            p.galley(
                pos2(right, r.rect.center().y - g.size().y / 2.0),
                g,
                color::ink_3(),
            );
            right -= space::S8;
        }
        let name = Rect::from_x_y_ranges(thumb.right() + space::S8..=right, r.rect.y_range());
        self.name(ui, name, a, color::ink());
        if show_remove {
            let btn = pos2(r.rect.right() - size::CONTROL, r.rect.top());
            self.remove_button(ui, btn, a, project, out);
        }
        self.interact(r, a, project, offline, out);
    }

    /// Hovering or focusing a tile or row, or its remove button, shows the button.
    fn shows_remove(&self, ui: &Ui, r: &egui::Response, a: &MediaAsset) -> bool {
        let renaming = self.renaming.as_ref().is_some_and(|(id, _)| *id == a.id);
        !renaming
            && (ui.rect_contains_pointer(r.rect)
                || r.has_focus()
                || self.remove_focus == Some(a.id))
    }

    fn remove_button(
        &mut self,
        ui: &mut Ui,
        min: egui::Pos2,
        a: &MediaAsset,
        project: &Project,
        out: &mut BinResponse,
    ) {
        let rect = Rect::from_min_size(min, vec2(size::CONTROL, size::CONTROL));
        // Over the tile, so the grid's next tile doesn't move up to the button. A stable id
        // keeps keyboard focus on it across frames.
        let b = ui
            .new_child(UiBuilder::new().max_rect(rect).id_salt(("remove", a.id)))
            .add(Button::icon(icon::X, tr!("bin.remove")));
        if b.has_focus() {
            self.remove_focus = Some(a.id);
        } else if self.remove_focus == Some(a.id) {
            self.remove_focus = None;
        }
        if b.clicked() {
            out.command = self.remove(project, a.id);
        }
    }

    /// The asset's name, or the rename field while it is being renamed.
    fn name(&mut self, ui: &mut Ui, rect: Rect, a: &MediaAsset, ink: egui::Color32) {
        if let Some((id, text)) = &mut self.renaming
            && *id == a.id
        {
            let name = a.display_name();
            let ext = split_ext(&name).1;
            let g = ui
                .painter()
                .layout_no_wrap(ext.to_owned(), theme::body(), color::ink_3());
            let w = (rect.width() - g.size().x - space::S4).max(0.0);
            let field = Rect::from_min_size(
                pos2(rect.left(), rect.center().y - size::CONTROL / 2.0),
                vec2(w, size::CONTROL),
            );
            // Focus once, when the field opens; asking every frame can drop fast typing.
            let opened = self.rename_field.replace(field).is_none();
            let r = put_over(ui, field, TextInput::new(text).width(w));
            if opened {
                r.request_focus();
            }
            let pos = pos2(
                field.right() + space::S4,
                rect.center().y - g.size().y / 2.0,
            );
            ui.painter().galley(pos, g, color::ink_3());
            return;
        }
        let galley = fit_text(ui, &a.display_name(), theme::body(), ink, rect.width());
        let pos = pos2(rect.left(), rect.center().y - galley.size().y / 2.0);
        ui.painter().galley(pos, galley, ink);
    }

    fn interact(
        &mut self,
        r: egui::Response,
        a: &MediaAsset,
        project: &Project,
        offline: bool,
        out: &mut BinResponse,
    ) {
        if offline {
            r.clone()
                .on_hover_text(tr!("bin.offline_path", path = a.path.display()));
        }
        if self.reveal == Some(a.id) {
            r.scroll_to_me(None);
            self.reveal = None;
        }
        if r.clicked() {
            let ids = self.visible_ids.clone().unwrap_or_default();
            self.select(a.id, r.ctx.input(|i| i.modifiers), &ids);
            r.request_focus();
        }
        r.widget_info(|| {
            egui::WidgetInfo::selected(
                egui::WidgetType::SelectableLabel,
                true,
                self.selected_ids.contains(&a.id),
                a.display_name(),
            )
        });
        let name = a.display_name();
        let (stem, _) = split_ext(&name);
        if r.double_clicked() {
            out.open = Some(a.id);
        }
        // The timeline takes it on drop.
        r.dnd_set_drag_payload(a.id);
        r.context_menu(|ui| {
            if !self.selected_ids.contains(&a.id) {
                self.select_only(a.id);
            }
            if offline && ui.button(tr!("bin.relink")).clicked() {
                out.relink = Some(a.id);
            }
            if ui.button(tr!("bin.rename")).clicked() {
                self.renaming = Some((a.id, stem.to_owned()));
                self.rename_field = None;
            }
            self.library_asset_menu(ui, project, out);
            let label = if self.selected_ids.len() > 1 {
                tr!("bin.remove_selected")
            } else {
                tr!("bin.remove")
            };
            if ui.button(label).clicked() {
                out.command = self.remove_selected(project);
                ui.close();
            }
        });
    }

    /// Runs even if a filter or scrolling hid the renamed row this frame.
    fn finish_rename(&mut self, ui: &Ui, project: &Project, out: &mut BinResponse) {
        if let Some((id, text)) = &self.renaming {
            let (enter, esc) = ui.ctx().input(|i| {
                // Clicking away commits, like Enter.
                let away = i.pointer.any_pressed()
                    && i.pointer
                        .press_origin()
                        .is_some_and(|p| !self.rename_field.is_some_and(|f| f.contains(p)));
                (
                    i.key_pressed(Key::Enter) || away,
                    i.key_pressed(Key::Escape),
                )
            });
            if enter
                && !esc
                && let Some(asset) = project.asset(*id)
            {
                let name = asset.display_name();
                let ext = split_ext(&name).1;
                let command = Command::RenameAsset {
                    id: *id,
                    name: Some(format!("{text}{ext}")),
                };
                out.command = Some(match out.command.take() {
                    Some(previous) => Command::Batch(vec![command, previous]),
                    None => command,
                });
            }
            if enter || esc {
                self.renaming = None;
                self.rename_field = None;
            }
        }
    }

    pub(crate) fn select_only(&mut self, id: AssetId) {
        self.selected = Some(id);
        self.selected_ids = HashSet::from([id]);
        self.selection_anchor = Some(id);
    }

    fn retain_visible(&mut self, ids: &[AssetId]) {
        // Existing callers can still assign the single inspector target directly.
        if let Some(id) = self.selected
            && !self.selected_ids.contains(&id)
        {
            self.select_only(id);
        }
        let visible: HashSet<_> = ids.iter().copied().collect();
        self.selected_ids.retain(|id| visible.contains(id));
        self.selected = self.selected.filter(|id| self.selected_ids.contains(id));
        if self.selected.is_none() {
            self.selected = ids
                .iter()
                .rev()
                .find(|id| self.selected_ids.contains(id))
                .copied();
        }
        self.selection_anchor = self.selection_anchor.filter(|id| visible.contains(id));
    }

    fn select(&mut self, id: AssetId, modifiers: egui::Modifiers, ids: &[AssetId]) {
        if modifiers.shift
            && let Some(start) = self
                .selection_anchor
                .and_then(|a| ids.iter().position(|i| *i == a))
            && let Some(end) = ids.iter().position(|i| *i == id)
        {
            if !modifiers.command {
                self.selected_ids.clear();
            }
            self.selected_ids
                .extend(&ids[start.min(end)..=start.max(end)]);
            self.selected = Some(id);
        } else if modifiers.command {
            if !self.selected_ids.insert(id) {
                self.selected_ids.remove(&id);
            }
            self.selected = ids
                .iter()
                .rev()
                .find(|id| self.selected_ids.contains(id))
                .copied();
            self.selection_anchor = Some(id);
        } else {
            self.select_only(id);
        }
    }

    fn forget_removed(&mut self, ids: &[AssetId]) {
        let removed: HashSet<_> = ids.iter().copied().collect();
        self.selected_ids.retain(|id| !removed.contains(id));
        self.selected = self.selected.filter(|id| !removed.contains(id));
        self.selection_anchor = self.selection_anchor.filter(|id| !removed.contains(id));
        self.renaming = self.renaming.take().filter(|(id, _)| !removed.contains(id));
        self.remove_focus = self.remove_focus.filter(|id| !removed.contains(id));
    }

    fn removal_command(&mut self, ids: Vec<AssetId>) -> Option<Command> {
        self.forget_removed(&ids);
        match ids.as_slice() {
            [] => None,
            [id] => Some(Command::RemoveAsset(*id)),
            _ => Some(Command::Batch(
                ids.into_iter().map(Command::RemoveAsset).collect(),
            )),
        }
    }

    fn remove_selected(&mut self, project: &Project) -> Option<Command> {
        let ids: Vec<_> = self.visible_ids.clone().unwrap_or_else(|| {
            visible(project.assets(), &self.query, self.sort)
                .into_iter()
                .map(|a| a.id)
                .collect()
        });
        self.retain_visible(&ids);
        let ids: Vec<_> = ids
            .into_iter()
            .filter(|id| self.selected_ids.contains(id))
            .collect();
        let usage = library::usage_counts(project);
        if let Some(id) = ids.iter().find(|id| usage.contains_key(id)) {
            self.confirm_remove = Some(*id);
            self.pending_remove = ids;
            return None;
        }
        self.removal_command(ids)
    }

    /// An individual hover button targets its asset; selected assets are removed together.
    fn remove(&mut self, project: &Project, id: AssetId) -> Option<Command> {
        if !self.selected_ids.contains(&id) {
            self.select_only(id);
        }
        self.remove_selected(project)
    }

    fn remove_warning(&mut self, ui: &mut Ui, project: &Project, id: AssetId) -> Option<Command> {
        let Some(asset) = project.asset(id) else {
            self.confirm_remove = None;
            self.pending_remove.clear();
            return None;
        };
        let mut ids = self.pending_remove.clone();
        if ids.is_empty() {
            ids.push(id);
        }
        ids.retain(|id| project.asset(*id).is_some());
        let usage = library::usage_counts(project);
        let used = ids.iter().filter(|id| usage.contains_key(id)).count();
        let n: usize = ids
            .iter()
            .map(|id| usage.get(id).copied().unwrap_or(0))
            .sum();
        let mut command = None;
        let title = if ids.len() > 1 {
            trn!("bin.remove_selected_title", ids.len())
        } else {
            tr!("bin.remove_title", name = asset.display_name())
        };
        let modal = j_ui::dialog::modal(
            ui.ctx(),
            egui::Id::new("remove_asset"),
            &title,
            320.0,
            |ui| {
                if ids.len() > 1 {
                    ui.label(trn!("bin.remove_selected_body", n, used = used));
                    ui.label(tr!("bin.files_retained"));
                } else {
                    ui.label(trn!("bin.remove_body", n));
                }
                ui.add_space(space::S16);
                let actions = j_ui::dialog::action_footer(
                    ui,
                    [
                        Button::secondary(tr!("prompt.cancel")),
                        Button::destructive(tr!("bin.remove_button")),
                    ],
                );
                if actions[1].clicked() {
                    command = self.removal_command(ids.clone());
                    ui.close();
                }
                if actions[0].clicked() {
                    ui.close();
                }
            },
        );
        if modal.should_close() {
            self.confirm_remove = None;
            self.pending_remove.clear();
        }
        command
    }
}

/// Results finished off-thread, per path, waiting for the UI thread.
type Done<T> = Arc<Mutex<Vec<(PathBuf, T)>>>;

/// Poster thumbnails, made on a job pool and kept on disk by `jvid_media::thumbnails`.
#[derive(Default)]
struct Thumbs {
    /// `None` in tests, which then load nothing.
    cache: Option<Arc<Caches>>,
    /// Posters finished off-thread, waiting to become textures.
    done: Done<egui::ColorImage>,
    /// `None` while a poster is in flight or failed; the placeholder shows.
    textures: HashMap<PathBuf, Option<TextureHandle>>,
    /// Filmstrips, loaded on first hover and skimmed from memory after.
    strip_requests: FilmstripRequests,
    strips: HashMap<PathBuf, Option<Vec<TextureHandle>>>,
    /// Re-entering a tile checks its source off-thread, including a completed strip.
    hovered: Option<PathBuf>,
}

/// The filmstrip frame under the cursor, `frac` of the way across a tile, of `n` frames.
fn skim_index(frac: f32, n: usize) -> usize {
    ((frac.clamp(0.0, 1.0) * n as f32) as usize).min(n.saturating_sub(1))
}

fn color_image(img: &image::RgbaImage) -> egui::ColorImage {
    let size = [img.width() as usize, img.height() as usize];
    egui::ColorImage::from_rgba_unmultiplied(size, img.as_raw())
}

impl Thumbs {
    /// The tile's picture: the cached poster, or a neutral placeholder until it's ready.
    /// `skim` is the hover position across the tile, 0 to 1, which swaps in a filmstrip frame.
    fn paint(&mut self, ui: &Ui, rect: Rect, asset: &MediaAsset, offline: bool, skim: Option<f32>) {
        // A source can go offline, or hover can move to an audio/title tile before the job
        // finishes. Its terminal result still needs draining and its CPU frames releasing.
        self.strip_requests.poll(ui.ctx(), &mut self.strips);
        let p = ui.painter();
        p.rect_filled(rect, CornerRadius::same(radius::CONTROL), color::raised());
        if offline {
            p.text(
                rect.center(),
                Align2::CENTER_CENTER,
                icon::CIRCLE_ALERT,
                theme::icon_font(),
                color::red(),
            );
            return;
        }
        if is_audio(asset) {
            p.text(
                rect.center(),
                Align2::CENTER_CENTER,
                icon::AUDIO,
                theme::icon_font(),
                color::ink_3(),
            );
            return;
        }
        if let Some(t) = &asset.text {
            // A title's own picture: its first line in its fill over black.
            p.rect_filled(rect, CornerRadius::same(radius::CONTROL), color::VIEWER);
            let [r, g, b, a] = jvid_render::solid::rgba8(t.color);
            let line = t.content.lines().next().unwrap_or_default();
            let galley = p.layout(
                line.to_owned(),
                theme::body_strong(),
                egui::Color32::from_rgba_unmultiplied(r, g, b, a),
                rect.width() - space::S16,
            );
            let at = rect.center() - galley.size() / 2.0;
            p.with_clip_rect(rect.shrink(space::S4))
                .galley(at, galley, color::ink());
            return;
        }
        if asset.sequence.is_some() {
            // A sequence: a little timeline of three tracks, shrunk to fit a list row.
            let (w, h) = (
                (rect.width() - space::S8).min(56.0),
                (rect.height() / 6.0).min(space::S4),
            );
            let left = rect.center().x - w / 2.0;
            let rows = [
                [0.0, 0.55, 0.62, 1.0],
                [0.18, 0.8, 0.8, 0.8],
                [0.0, 0.4, 0.46, 0.9],
            ];
            for (i, [a, b, c, d]) in rows.into_iter().enumerate() {
                let y = rect.center().y + (i as f32 - 1.0) * 2.0 * h - h / 2.0;
                for (from, to) in [(a, b), (c, d)].into_iter().filter(|(f, t)| t > f) {
                    let bar = Rect::from_x_y_ranges(left + from * w..=left + to * w, y..=y + h);
                    p.rect_filled(bar, CornerRadius::same(1), color::ink_3());
                }
            }
            return;
        }
        let Some(probe) = &asset.probe else { return };
        if skim.is_some() && self.hovered.as_deref() != Some(&asset.path) {
            self.hovered = Some(asset.path.clone());
            if let Some(caches) = &self.cache {
                caches
                    .filmstrips
                    .refresh_source(caches, &asset.path, ui.ctx());
            }
        } else if skim.is_none() && self.hovered.as_deref() == Some(&asset.path) {
            self.hovered = None;
        }
        for (path, img) in self.done.lock().unwrap().drain(..) {
            let tex = ui
                .ctx()
                .load_texture(path.display().to_string(), img, Default::default());
            self.textures.insert(path, Some(tex));
        }
        self.strip_requests.refresh(
            ui.ctx(),
            self.cache.as_deref(),
            &asset.path,
            probe.duration,
            &mut self.strips,
            skim.is_some(),
        );
        if let Some(frac) = skim
            && let Some(Some(texs)) = self.strips.get(&asset.path)
            && !texs.is_empty()
        {
            letterbox(ui, rect, &texs[skim_index(frac, texs.len())]);
            return;
        }
        match self.textures.get(&asset.path) {
            Some(Some(tex)) => letterbox(ui, rect, tex),
            Some(None) => {}
            None => {
                self.textures.insert(asset.path.clone(), None);
                let (done, ctx, path) = (self.done.clone(), ui.ctx().clone(), asset.path.clone());
                let Some(c) = &self.cache else { return };
                c.thumbs
                    .submit_poster(&c.jobs, path.clone(), probe.duration, move |r| match r {
                        Ok(img) => {
                            done.lock().unwrap().push((path, color_image(&img)));
                            ctx.request_repaint();
                        }
                        Err(e) => tracing::warn!("thumbnail for {}: {e}", path.display()),
                    });
            }
        }
    }
}

/// Paints `tex` letterboxed inside the 16:9 tile.
fn letterbox(ui: &Ui, rect: Rect, tex: &TextureHandle) {
    let t = tex.size_vec2();
    let r = Rect::from_center_size(rect.center(), t * (rect.size() / t).min_elem());
    egui::Image::new(tex)
        .corner_radius(radius::CONTROL)
        .paint_at(ui, r);
}

/// The Text tab's presets in `Text::presets` order: name, one line on what it makes, and
/// its style with the text a new one starts with.
pub(crate) fn presets() -> [(&'static str, &'static str, Text); 3] {
    let shown = [
        (
            tr!("bin.title"),
            tr!("bin.title_about"),
            tr!("bin.title_text"),
        ),
        (
            tr!("bin.lower_third"),
            tr!("bin.lower_third_about"),
            tr!("bin.lower_third_text"),
        ),
        (
            tr!("bin.caption"),
            tr!("bin.caption_about"),
            tr!("bin.caption_text"),
        ),
    ];
    let mut out = Text::presets().map(|(_, t)| ("", "", t));
    for ((name, about, text), (n, a, content)) in out.iter_mut().zip(shown) {
        (*name, *about, text.content) = (n, a, content.into());
    }
    out
}

/// The Text tab: two columns of tiles, each its preset drawn on the thumbnail frame (`tiles`,
/// black until drawn) over its name and what it makes, adding a text asset to the bin when
/// clicked or dragged out. Returns whether a preset drag needs a new asset payload.
fn text_presets(ui: &mut Ui, tiles: &[Option<egui::TextureId>; 3], out: &mut BinResponse) -> bool {
    ui.add(egui::Label::new(tr!("bin.text_presets_hint")).wrap());
    let mut added = false;
    let w = ((ui.available_width() - space::S8) / 2.0).floor();
    let inner = w - 2.0 * space::S4;
    let thumb_h = inner * 9.0 / 16.0;
    let p = ui.painter().clone();
    let laid: Vec<_> = presets()
        .into_iter()
        .zip(tiles)
        .map(|((name, about, text), tex)| {
            let n = p.layout(name.into(), theme::body_strong(), color::ink(), inner);
            let a = p.layout(about.into(), theme::body(), color::ink_3(), inner);
            (name, text, tex, n, a)
        })
        .collect();
    egui::ScrollArea::vertical()
        .auto_shrink(false)
        .show(ui, |ui| {
            ui.spacing_mut().item_spacing = vec2(space::S8, space::S8);
            for row in laid.chunks(2) {
                // Both tiles in a row as tall as the taller one's two text lines.
                let text_h = row
                    .iter()
                    .map(|(.., n, a)| n.size().y + a.size().y)
                    .fold(0.0, f32::max);
                let h = space::S4 + thumb_h + space::S4 + text_h + space::S8;
                ui.horizontal(|ui| {
                    for (name, text, tex, n, a) in row {
                        let (rect, r) = ui.allocate_exact_size(vec2(w, h), Sense::click_and_drag());
                        if *name == laid[0].0 {
                            crate::app::tutorial::anchor_in(ui, "bin.title", rect);
                        }
                        r.widget_info(|| {
                            egui::WidgetInfo::labeled(egui::WidgetType::Button, true, *name)
                        });
                        let p = ui.painter();
                        if r.hovered() {
                            p.rect_filled(
                                rect,
                                CornerRadius::same(radius::CONTROL),
                                color::raised(),
                            );
                        }
                        let thumb = Rect::from_min_size(
                            rect.min + vec2(space::S4, space::S4),
                            vec2(inner, thumb_h),
                        );
                        match tex {
                            Some(id) => {
                                egui::Image::new((*id, thumb.size()))
                                    .corner_radius(radius::SMALL)
                                    .paint_at(ui, thumb);
                            }
                            None => {
                                let corner = CornerRadius::same(radius::SMALL);
                                p.rect_filled(thumb, corner, egui::Color32::BLACK);
                            }
                        }
                        let at = thumb.left_bottom() + vec2(0.0, space::S4);
                        p.galley(at, n.clone(), color::ink());
                        p.galley(at + vec2(0.0, n.size().y), a.clone(), color::ink_3());
                        if r.has_focus() {
                            p.add(j_ui::widgets::focus_ring(rect, radius::CONTROL));
                        }
                        let dragged = r.drag_started();
                        if dragged || r.clicked() {
                            if dragged {
                                out.command = Some(Command::AddText {
                                    name: (*name).into(),
                                    text: text.clone(),
                                });
                            } else {
                                out.text_clip = Some(((*name).into(), text.clone()));
                            }
                            added |= dragged;
                        }
                    }
                });
            }
        });
    added
}

/// An Effects tab list row: padding, the 80x45 thumbnail, and its name over two lines.
const FX_ROW: f32 = 2.0 * space::S4 + 50.0;
const FX_THUMB: egui::Vec2 = vec2(80.0, 45.0);

/// The Media tab's Grid View and List View toggle, shared by the Effects tab.
fn view_toggle(ui: &mut Ui, list: &mut bool) {
    if ui
        .add(Button::icon(icon::GRID, tr!("bin.grid_view")).on(!*list))
        .clicked()
    {
        *list = false;
    }
    if ui
        .add(Button::icon(icon::LIST, tr!("bin.list_view")).on(*list))
        .clicked()
    {
        *list = true;
    }
}

/// `w` at `rect` over what's already laid out, leaving the layout cursor where it was.
fn put_over(ui: &mut Ui, rect: Rect, w: impl egui::Widget) -> egui::Response {
    ui.new_child(UiBuilder::new().max_rect(rect)).add(w)
}

/// An effect's name in Body Strong, then Error or Disabled when it is, on one line `width` wide.
fn fx_name(ui: &Ui, row: &crate::effects::Row, width: f32) -> std::sync::Arc<egui::Galley> {
    let mut job = egui::text::LayoutJob::default();
    let ink = if row.disabled {
        color::ink_3()
    } else {
        color::ink()
    };
    job.append(
        &row.name,
        0.0,
        egui::TextFormat::simple(theme::body_strong(), ink),
    );
    let tag = match (&row.error, row.disabled) {
        (Some(_), _) => Some((tr!("bin.fx_error"), color::red())),
        (None, true) => Some((tr!("bin.fx_disabled"), color::ink_3())),
        _ => None,
    };
    if let Some((tag, ink)) = tag {
        job.append(tag, 6.0, egui::TextFormat::simple(theme::body(), ink));
    }
    job.wrap.max_width = width;
    job.wrap.max_rows = 1;
    ui.fonts_mut(|f| f.layout_job(job))
}

impl MediaBin {
    /// The Effects tab: the effects folder's files, Bundled then My Effects, each its effect on
    /// the thumbnail frame with what it does or why it doesn't load, applied by dragging onto a
    /// clip or to the selected clips by double-click or Apply.
    fn effects_tab(&mut self, ui: &mut Ui, out: &mut BinResponse) {
        let dir = crate::effects::dir();
        let reveal_w = 136.0;
        let (bar, reveal_bar, rect) = bottom_bar(ui.max_rect(), reveal_w);
        let (new, open) = crate::editor::soft(ui, |ui| {
            let new = Button::secondary(tr!("bin.new_effect"))
                .with_icon(icon::PLUS)
                .width(bar.width());
            let open = Button::secondary(tr!("bin.open_effects")).width(reveal_w);
            (ui.put(bar, new), ui.put(reveal_bar, open))
        });
        if new.clicked()
            && let Some(dir) = &dir
        {
            match crate::effects::create(dir) {
                Ok(path) => crate::export::queue::reveal(&path),
                Err(e) => tracing::warn!("effects: can't create a new effect: {e}"),
            }
        }
        if open.clicked()
            && let Some(dir) = &dir
        {
            // `reveal` opens a file's folder; any child of the folder works.
            crate::export::queue::reveal(&dir.join("effect.wgsl"));
        }
        let rows = crate::effects::with(|lib| lib.rows(&self.fx_query));
        let empty_folder =
            rows.is_empty() && crate::effects::with(|l| l.entries().next().is_none());
        ui.scope_builder(UiBuilder::new().max_rect(rect), |ui| {
            ui.spacing_mut().item_spacing = vec2(space::S4, space::S8);
            ui.horizontal(|ui| {
                let search_w = rect.width() - 2.0 * size::CONTROL - 2.0 * space::S4;
                ui.add(TextInput::search(&mut self.fx_query).width(search_w.max(48.0)));
                let mut list = !self.fx_grid;
                view_toggle(ui, &mut list);
                self.fx_grid = !list;
            });
            if rows.is_empty() {
                if empty_folder && self.fx_query.trim().is_empty() {
                    j_ui::empty_state::EmptyState::new(
                        icon::SLIDERS,
                        tr!("empty.effects"),
                        tr!("bin.fx_empty"),
                    )
                    .show(ui);
                } else if j_ui::empty_state::EmptyState::new(
                    icon::SEARCH,
                    tr!("empty.search_effects"),
                    tr!("empty.search_help"),
                )
                .action(tr!("empty.clear_search"))
                .show(ui)
                .action
                .is_some_and(|r| r.clicked())
                {
                    self.fx_query.clear();
                }
                return;
            }
            let (bundled, mine): (Vec<_>, Vec<_>) = rows.iter().partition(|r| r.bundled);
            egui::ScrollArea::vertical()
                .auto_shrink(false)
                .show(ui, |ui| {
                    ui.spacing_mut().item_spacing.y = 0.0;
                    let groups = [(tr!("bin.fx_bundled"), bundled), (tr!("bin.fx_mine"), mine)];
                    for (i, (title, rows)) in groups.into_iter().enumerate() {
                        if rows.is_empty() {
                            continue;
                        }
                        if i > 0 {
                            ui.add_space(space::S8);
                        }
                        let (head, _) = ui.allocate_exact_size(
                            vec2(ui.available_width(), size::CONTROL),
                            Sense::hover(),
                        );
                        ui.painter().text(
                            head.left_center(),
                            Align2::LEFT_CENTER,
                            title,
                            theme::body_strong(),
                            color::ink_3(),
                        );
                        if self.fx_grid {
                            self.effect_tiles(ui, &rows, dir.as_deref(), out);
                        } else {
                            for row in rows {
                                self.effect_row(ui, row, dir.as_deref(), out);
                            }
                        }
                    }
                    ui.add_space(space::S12);
                    ui.label(
                        egui::RichText::new(tr!("bin.fx_hint"))
                            .small()
                            .color(color::ink_3()),
                    );
                });
        });
        crate::effects::drag::ghost(ui);
    }

    /// A list row in fixed columns: thumbnail, name over two lines of description, then Apply
    /// and More. Hovering changes only the fill.
    fn effect_row(
        &mut self,
        ui: &mut Ui,
        row: &crate::effects::Row,
        dir: Option<&std::path::Path>,
        out: &mut BinResponse,
    ) {
        let w = ui.available_width();
        let (rect, r) = ui.allocate_exact_size(vec2(w, FX_ROW), Sense::click_and_drag());
        r.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, true, &row.name));
        self.fx_fill(ui, rect, row);
        let inset = rect.shrink(space::S4);
        let thumb = Rect::from_min_size(
            pos2(inset.left(), inset.center().y - FX_THUMB.y / 2.0),
            FX_THUMB,
        );
        crate::effects::paint_thumb(ui, thumb, row);
        let confirming = self.fx_confirm_delete.as_deref() == Some(row.stem.as_str());
        let button_w = if confirming { 64.0 } else { size::CONTROL };
        let buttons = 2.0 * button_w + space::S4;
        let text = Rect::from_x_y_ranges(
            thumb.right() + space::S8..=inset.right() - buttons - space::S8,
            inset.y_range(),
        );
        let name = fx_name(ui, row, text.width());
        let about = if confirming {
            let msg = tr!(
                "bin.fx_delete_confirm",
                file = format_args!("{}.wgsl", row.stem)
            );
            let mut job =
                egui::text::LayoutJob::simple(msg, theme::body(), color::red(), text.width());
            job.wrap.max_rows = 2;
            job
        } else {
            let ink = if row.error.is_some() {
                color::red()
            } else {
                color::ink_3()
            };
            crate::effects::about(row, text.width(), 2, ink)
        };
        let about = ui.fonts_mut(|f| f.layout_job(about));
        let top = text.center().y - (name.size().y + 2.0 + 2.0 * 16.0) / 2.0;
        let p = ui.painter();
        p.galley(pos2(text.left(), top), name.clone(), color::ink());
        let below = pos2(text.left(), top + name.size().y + 2.0);
        p.galley(below, about.clone(), color::ink_3());
        // A compiler message can run long; descriptions are clamped to two lines, as drawn.
        let r = match &row.error {
            Some(e) if about.elided && !confirming => r.on_hover_text(e),
            _ => r,
        };
        self.fx_interact(ui, &r, row, dir, out);
        let mut right = inset.right();
        let mut column = |ui: &mut Ui, b: Button| {
            let at = Rect::from_min_size(
                pos2(right - button_w, rect.center().y - size::CONTROL / 2.0),
                vec2(button_w, size::CONTROL),
            );
            right -= button_w + space::S4;
            put_over(ui, at, b.width(button_w))
        };
        if confirming {
            if column(ui, Button::destructive(tr!("bin.fx_delete"))).clicked()
                && let Some(dir) = dir
                && let Err(e) = crate::effects::delete(dir, &row.stem)
            {
                tracing::warn!("effects: can't delete {}: {e}", row.stem);
            }
            if column(ui, Button::ghost(tr!("prompt.cancel"))).clicked()
                || ui.input(|i| i.key_pressed(Key::Escape))
            {
                self.fx_confirm_delete = None;
            }
            return;
        }
        let more = column(ui, Button::icon(icon::ELLIPSIS, tr!("bin.fx_more")));
        egui::Popup::menu(&more).show(|ui| self.fx_menu(ui, row, dir, out));
        let apply =
            Button::icon(icon::PLUS, tr!("bin.fx_apply_selected")).state(self.apply_state(row));
        if column(ui, apply).clicked() {
            out.apply_effect = Some(row.stem.clone());
        }
    }

    /// Grid tiles: the thumbnail across the tile over the name, with Apply in its corner on hover.
    fn effect_tiles(
        &mut self,
        ui: &mut Ui,
        rows: &[&crate::effects::Row],
        dir: Option<&std::path::Path>,
        out: &mut BinResponse,
    ) {
        let gap = space::S8;
        let w = ui.available_width();
        let cols = ((w + gap) / (TILE_MIN + gap)).floor().max(1.0) as usize;
        let tile_w = (w - gap * (cols as f32 - 1.0)) / cols as f32;
        let thumb_w = tile_w - 2.0 * space::S4;
        let tile = vec2(tile_w, space::S4 + thumb_w * 9.0 / 16.0 + 6.0 + ROW);
        for chunk in rows.chunks(cols) {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = gap;
                for row in chunk {
                    let (rect, r) = ui.allocate_exact_size(tile, Sense::click_and_drag());
                    r.widget_info(|| {
                        egui::WidgetInfo::labeled(egui::WidgetType::Button, true, &row.name)
                    });
                    self.fx_fill(ui, rect, row);
                    let thumb = Rect::from_min_size(
                        rect.min + vec2(space::S4, space::S4),
                        vec2(thumb_w, thumb_w * 9.0 / 16.0),
                    );
                    crate::effects::paint_thumb(ui, thumb, row);
                    let name = fx_name(ui, row, thumb_w);
                    let at = pos2(thumb.left(), thumb.bottom() + 6.0);
                    ui.painter().galley(at, name, color::ink());
                    // Tiles show no description, so it's the tooltip.
                    let ink = if row.error.is_some() {
                        color::red()
                    } else {
                        color::ink()
                    };
                    let r = r.on_hover_ui(|ui| {
                        ui.label(crate::effects::about(row, 320.0, 8, ink));
                    });
                    self.fx_interact(ui, &r, row, dir, out);
                    if ui.rect_contains_pointer(rect) || r.has_focus() {
                        let at = Rect::from_min_size(
                            thumb.right_top() + vec2(-space::S4 - size::CONTROL, space::S4),
                            Vec2::splat(size::CONTROL),
                        );
                        ui.painter()
                            .rect_filled(at, radius::CONTROL, color::panel());
                        let apply = Button::icon(icon::PLUS, tr!("bin.fx_apply_selected"))
                            .state(self.apply_state(row));
                        if put_over(ui, at, apply).clicked() {
                            out.apply_effect = Some(row.stem.clone());
                        }
                    }
                }
            });
            ui.add_space(space::S4);
        }
    }

    /// Selected or hovered (by the pointer over `rect`, so its buttons don't clear it), the fill.
    fn fx_fill(&self, ui: &Ui, rect: Rect, row: &crate::effects::Row) {
        let selected = self.fx_selected.as_deref() == Some(row.stem.as_str());
        let fill = if selected {
            color::blue().gamma_multiply(0.2)
        } else if ui.rect_contains_pointer(rect) {
            color::raised()
        } else {
            return;
        };
        ui.painter().rect_filled(rect, radius::CONTROL, fill);
    }

    /// Apply works on a usable effect with video clips selected.
    fn apply_state(&self, row: &crate::effects::Row) -> j_ui::widgets::State {
        if self.fx_apply && row.error.is_none() && !row.disabled {
            j_ui::widgets::State::Live
        } else {
            j_ui::widgets::State::Disabled
        }
    }

    /// A row's or tile's click selects, double-click applies, drag goes onto a clip, and
    /// right-click opens its menu.
    fn fx_interact(
        &mut self,
        ui: &Ui,
        r: &egui::Response,
        row: &crate::effects::Row,
        dir: Option<&std::path::Path>,
        out: &mut BinResponse,
    ) {
        if r.has_focus() {
            ui.painter()
                .add(j_ui::widgets::focus_ring(r.rect, radius::CONTROL));
        }
        if r.clicked() {
            self.fx_selected = Some(row.stem.clone());
        }
        if row.error.is_none() && !row.disabled {
            if r.double_clicked() {
                out.apply_effect = Some(row.stem.clone());
            }
            // Timeline and Program resolve the recipient under the pointer.
            r.dnd_set_drag_payload(crate::effects::Drag(row.stem.clone()));
        }
        r.context_menu(|ui| self.fx_menu(ui, row, dir, out));
    }

    /// A row's menu, from right-click or More.
    fn fx_menu(
        &mut self,
        ui: &mut Ui,
        row: &crate::effects::Row,
        dir: Option<&std::path::Path>,
        out: &mut BinResponse,
    ) {
        self.fx_selected = Some(row.stem.clone());
        if row.error.is_none() && ui.button(tr!("bin.fx_apply_selected")).clicked() {
            out.apply_effect = Some(row.stem.clone());
        }
        let Some(dir) = dir else { return };
        if ui.button(tr!("bin.fx_reveal")).clicked() {
            crate::export::queue::reveal(&dir.join(format!("{}.wgsl", row.stem)));
        }
        if ui.button(tr!("bin.fx_duplicate")).clicked()
            && let Err(e) = crate::effects::duplicate(dir, &row.stem)
        {
            tracing::warn!("effects: can't duplicate {}: {e}", row.stem);
        }
        let toggle = if row.disabled {
            tr!("bin.fx_enable")
        } else {
            tr!("bin.fx_disable")
        };
        if ui.button(toggle).clicked()
            && let Err(e) = crate::effects::set_disabled(dir, &row.stem, !row.disabled)
        {
            tracing::warn!("effects: can't change {}: {e}", row.stem);
        }
        if !row.bundled && ui.button(tr!("bin.fx_delete")).clicked() {
            self.fx_confirm_delete = Some(row.stem.clone());
        }
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use jvid_core::model::ProbeInfo;
    use jvid_core::time::Time;

    use super::*;

    fn asset(id: u64, path: &str, secs: i64) -> MediaAsset {
        MediaAsset {
            id: AssetId(id),
            path: PathBuf::from(path),
            probe: Some(ProbeInfo {
                duration: Time(secs * FLICKS_PER_SECOND),
                ..Default::default()
            }),
            name: None,
            in_point: None,
            out_point: None,
            solid: None,
            text: None,
            annotation: None,
            generated_caption: false,
            sequence: None,
        }
    }

    fn names(v: Vec<&MediaAsset>) -> Vec<String> {
        v.iter().map(|a| a.display_name()).collect()
    }

    #[test]
    fn filter_and_sort() {
        let mut renamed = asset(3, "c.mkv", 30);
        renamed.name = Some("Alpha".into());
        let all = [
            asset(1, "/x/clutch.mkv", 47),
            asset(2, "Bravo.mp4", 7500),
            renamed,
        ];
        assert_eq!(
            names(visible(&all, "", 0)),
            ["clutch.mkv", "Bravo.mp4", "Alpha"]
        );
        assert_eq!(
            names(visible(&all, "", 1)),
            ["Alpha", "Bravo.mp4", "clutch.mkv"]
        );
        assert_eq!(
            names(visible(&all, "", 2)),
            ["Bravo.mp4", "clutch.mkv", "Alpha"]
        );
        assert_eq!(names(visible(&all, " ALP ", 0)), ["Alpha"]);
        // Searches the shown name, not the path.
        assert!(visible(&all, "x/", 0).is_empty());
    }

    #[test]
    fn remove_warns_only_when_in_use() {
        use jvid_core::history::History;
        use jvid_core::model::{NewClip, TrackKind};
        let mut h = History::new(Project::default());
        h.apply(Command::AddAsset("a.mkv".into())).unwrap();
        h.apply(Command::AddAsset("b.mkv".into())).unwrap();
        let track = match h.apply(Command::AddTrack {
            kind: TrackKind::Video,
            name: "V1".into(),
        }) {
            Ok(jvid_core::history::Created::Track(t)) => t,
            r => panic!("{r:?}"),
        };
        let clip = NewClip {
            asset: AssetId(1),
            source_in: Time(0),
            source_out: Time(10),
            start: Time(0),
            link: None,
        };
        h.apply(Command::AddClip { track, clip }).unwrap();

        let mut bin = MediaBin {
            selected: Some(AssetId(2)),
            ..Default::default()
        };
        assert!(bin.remove(h.project(), AssetId(1)).is_none());
        assert_eq!(bin.confirm_remove, Some(AssetId(1)));
        assert!(matches!(
            bin.remove(h.project(), AssetId(2)),
            Some(Command::RemoveAsset(AssetId(2)))
        ));
        assert_eq!(bin.selected, None);
    }

    #[test]
    fn duration_labels() {
        assert_eq!(duration_label(&asset(1, "a", 47)).unwrap(), "0:47");
        assert_eq!(duration_label(&asset(1, "a", 7471)).unwrap(), "2:04:31");
        assert_eq!(duration_label(&asset(1, "a", 0)), None);
        let mut short = asset(1, "a", 0);
        short.probe.as_mut().unwrap().duration = Time(FLICKS_PER_SECOND * 4 / 10);
        assert_eq!(duration_label(&short).unwrap(), "0:00.4");
    }

    #[test]
    fn effects_bar_matches_the_media_bar() {
        let panel = Rect::from_min_size(pos2(0.0, 0.0), vec2(320.0, 400.0));
        let (import, solid, above) = bottom_bar(panel, 88.0);
        let (new, reveal, fx_above) = bottom_bar(panel, 136.0);
        assert_eq!(above, fx_above);
        assert_eq!((import.min, solid.max), (new.min, reveal.max));
        assert_eq!(import.height(), CONTROL);
        assert_eq!(new.height(), reveal.height());
        assert_eq!(reveal.left() - new.right(), solid.left() - import.right());
    }

    #[test]
    fn split_ext_keeps_the_extension() {
        assert_eq!(split_ext("clip.v2.mkv"), ("clip.v2", ".mkv"));
        assert_eq!(split_ext("noext"), ("noext", ""));
        assert_eq!(split_ext(".hidden"), (".hidden", ""));
    }

    #[test]
    fn skim_maps_cursor_x_to_frame() {
        assert_eq!(skim_index(0.0, 10), 0);
        assert_eq!(skim_index(0.55, 10), 5);
        assert_eq!(skim_index(1.0, 10), 9);
        assert_eq!(skim_index(-0.2, 10), 0);
        assert_eq!(skim_index(3.0, 10), 9);
        assert_eq!(skim_index(0.5, 0), 0);
        // Frame i of a 10 s clip's strip sits at i seconds.
        let clip = asset(1, "a", 10);
        assert_eq!(
            skim_index(0.35, 10) as i64 * FLICKS_PER_SECOND,
            3 * FLICKS_PER_SECOND
        );
        assert!(!is_audio(&clip));
    }

    #[test]
    fn skimming_a_cached_strip_decodes_nothing() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let d = std::env::temp_dir().join(format!("jvid-skim-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        let clip = d.join("clip.mp4");
        std::fs::write(&clip, [0]).unwrap();
        let grabs = Arc::new(AtomicUsize::new(0));
        let g = grabs.clone();
        let cache = Arc::new(Cache::with_grab(
            d.join("cache"),
            u64::MAX,
            Box::new(move |_, _, _| {
                g.fetch_add(1, Ordering::SeqCst);
                Ok(image::RgbaImage::new(jvid_media::thumbnails::WIDTH, 90))
            }),
        ));
        let a = asset(1, clip.to_str().unwrap(), 10);
        let dur = a.probe.as_ref().unwrap().duration;
        // Warm the disk cache, as an earlier session would have.
        cache.poster(&clip, dur).unwrap();
        cache.filmstrip(&clip, dur).unwrap();
        grabs.store(0, Ordering::SeqCst);

        let mut thumbs = Thumbs {
            cache: Some(Arc::new(Caches {
                thumbs: cache,
                peaks: Arc::new(waveforms::Cache::new(d.join("cache"), u64::MAX)),
                jobs: Pool::new(1),
                proxies: Arc::new(Proxies::new(d.join("proxies"))),
                transcripts: d.join("transcripts"),
                filmstrips: Filmstrips::default(),
            })),
            ..Default::default()
        };
        let ctx = egui::Context::default();
        let rect = Rect::from_min_size(pos2(0.0, 0.0), vec2(160.0, 90.0));
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        for i in 0.. {
            let mut out = ctx.run_ui(Default::default(), |ui| {
                thumbs.paint(ui, rect, &a, false, Some((i % 20) as f32 / 20.0));
            });
            out.textures_delta.clear();
            let strip = matches!(thumbs.strips.get(&clip), Some(Some(v)) if v.len() == 10);
            if (strip && i > 50) || std::time::Instant::now() > deadline {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert!(matches!(thumbs.strips.get(&clip), Some(Some(v)) if v.len() == 10));
        assert_eq!(grabs.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn hovering_a_tile_leaves_the_next_one_where_it_was() {
        if !j_ui::test_support::gpu() {
            return;
        }
        let mut history = jvid_core::history::History::new(Project::default());
        let probe = |secs| ProbeInfo {
            duration: Time(secs * FLICKS_PER_SECOND),
            width: Some(1920),
            height: Some(1080),
            ..Default::default()
        };
        let items = vec![
            ("/m/a.mkv".into(), probe(10)),
            ("/m/b.mkv".into(), probe(20)),
        ];
        history.apply(Command::Import(items)).unwrap();
        let mut fresh = true;
        let mut h = egui_kittest::Harness::builder()
            .with_size([320.0, 300.0])
            .wgpu()
            .build_ui_state(
                move |ui, (bin, project): &mut (MediaBin, Project)| {
                    if !crate::test_util::install_theme(ui, &mut fresh) {
                        bin.show(ui, project, false, false, &HashSet::new());
                    }
                },
                (MediaBin::default(), history.project().clone()),
            );
        h.run();
        use egui_kittest::kittest::Queryable;
        let first_tile = h.get_by_label("a.mkv").rect();
        let second_tile = h.get_by_label("b.mkv").rect();
        // The second tile's left edge, below the remove button and above the badges.
        let second = |h: &mut egui_kittest::Harness<'_, (MediaBin, Project)>| {
            let img = h.render().expect("render");
            let y = (second_tile.top() + second_tile.height() * 0.4) as u32;
            let fill = |x| img.get_pixel(x, y).0[..3] == color::raised().to_array()[..3];
            let first_end = (0..320).skip_while(|&x| !fill(x)).find(|&x| !fill(x));
            (first_end.unwrap()..320).find(|&x| fill(x))
        };
        let rest = second(&mut h);
        // On the first tile's name, clear of the skim line across its thumbnail.
        h.hover_at(pos2(first_tile.center().x, first_tile.bottom() - ROW / 2.0));
        h.run();
        assert!(h.query_by_label(tr!("bin.remove")).is_some());
        assert_eq!(second(&mut h), rest);
    }

    /// The reported 0:00 WAV: probe truncated durations and the label floored them.
    #[test]
    fn corpus_wav_has_a_duration_label() {
        let Some(dir) = jvid_media::test_media::corpus() else {
            return;
        };
        jvid_media::ffmpeg::init().unwrap();
        let probe = jvid_media::probe::probe(&dir.join("tone-1khz.wav")).unwrap();
        let mut a = asset(1, "tone-1khz.wav", 0);
        a.probe = Some(probe);
        assert!(is_audio(&a));
        assert_eq!(duration_label(&a).unwrap(), "0:05");
    }
}
