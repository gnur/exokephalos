use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsStr;
use std::io::{Cursor, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Instant;

use anyhow::{Context, Result, bail};
use base64::Engine as _;
use ratatui::Frame;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span, Text};
use ratatui::widgets::{Block, Borders, List, ListItem, ListState, Paragraph, Wrap};
use tempfile::Builder as TempFileBuilder;
use xo::keymap::{ACTION_ALIASES, ACTION_NAMES, KeyMap};
use xo::steel_plugin::PluginChoice;
use xo_core::behavior::{Query, WorkspaceBehavior};
use xo_core::domain::{Frontmatter, FrontmatterValue};
use xo_core::encryption;
use xo_core::projection::Diagnostic;
use xo_core::sync_state::{DurableOperation, SyncStatus};
use xo_core::{Conflict, Note, NoteId, NoteRevision, RevisionId};
use zeroize::Zeroizing;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Pane {
    Tags,
    Notes,
    Preview,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Mode {
    Normal,
    Search,
    CreateTitle,
    CreateEncryptedTitle,
    Goto,
    ViewPicker,
    ActionPicker,
    ItemActionPicker,
    TagPicker,
    CaptureUrl,
    PluginInput,
    PluginResults,
    Conflicts,
    Clients,
    Sync,
}

struct PreviewImage {
    start_row: usize,
    id: u32,
    columns: u16,
    rows: u16,
    pixel_width: u32,
    pixel_height: u32,
    base64_png: String,
}

pub struct App {
    pub workspace_id: String,
    pub behavior: WorkspaceBehavior,
    pub notes: Vec<Note>,
    pub deleted: BTreeMap<NoteId, Note>,
    pub conflicts: Vec<Conflict>,
    pub conflict_history: BTreeMap<NoteId, Vec<(RevisionId, NoteRevision)>>,
    pub connected_clients: Vec<String>,
    pub client_id: String,
    pub diagnostics: Vec<Diagnostic>,
    pub operations: Vec<DurableOperation>,
    pub sync: Option<SyncStatus>,
    pub active_view: String,
    pub active_subview: Option<String>,
    pub search: String,
    pub selected_tags: BTreeSet<String>,
    pub tags_visible: bool,
    pub pane: Pane,
    pub mode: Mode,
    pub selected: usize,
    pub selected_notes: BTreeSet<NoteId>,
    pub tag_index: usize,
    pub tag_picker_index: usize,
    pub tag_picker_tags: BTreeSet<String>,
    pub action_query: String,
    pub action_index: usize,
    pub keymap: KeyMap,
    pub capture_url: String,
    pub plugin_input: String,
    pub plugin_action: Option<String>,
    pub plugin_prompt: String,
    pub plugin_results: Vec<PluginChoice>,
    pub plugin_index: usize,
    pub create_title: String,
    pub goto_input: String,
    pub goto_index: usize,
    pub message: String,
    pub decrypted_preview: Option<Zeroizing<String>>,
    pub projection_root: Option<PathBuf>,
    pub kitty_graphics: bool,
    pub preview_g_pending: Option<Instant>,
    pub(crate) preview_scroll: usize,
    pub(crate) preview_max_scroll: usize,
    pub(crate) preview_viewport_height: usize,
    preview_image_cache_key: Option<(NoteId, String, [u8; 32], u16)>,
    preview_note_id: Option<NoteId>,
    preview_markdown: String,
    preview_images: Vec<PreviewImage>,
    preview_inner: Rect,
    active_kitty_ids: Vec<u32>,
    loaded_kitty_ids: BTreeSet<u32>,
    sort_descending: bool,
}

impl App {
    pub fn new(behavior: WorkspaceBehavior, notes: Vec<Note>) -> Self {
        let active_view = behavior.default_view.clone();
        let active_view_descriptor = behavior.views.iter().find(|view| view.id == active_view);
        let tags_visible = active_view_descriptor.is_none_or(|view| view.show_tags);
        let active_subview = active_view_descriptor
            .and_then(|view| view.subviews.first())
            .map(|subview| subview.id.clone());
        Self {
            workspace_id: String::new(),
            behavior,
            notes,
            deleted: BTreeMap::new(),
            conflicts: vec![],
            conflict_history: BTreeMap::new(),
            connected_clients: vec![],
            client_id: String::new(),
            diagnostics: vec![],
            operations: vec![],
            sync: None,
            active_view,
            active_subview,
            search: String::new(),
            selected_tags: BTreeSet::new(),
            tags_visible,
            pane: Pane::Notes,
            mode: Mode::Normal,
            selected: 0,
            selected_notes: BTreeSet::new(),
            tag_index: 0,
            tag_picker_index: 0,
            tag_picker_tags: BTreeSet::new(),
            action_query: String::new(),
            action_index: 0,
            keymap: KeyMap::default(),
            capture_url: String::new(),
            plugin_input: String::new(),
            plugin_action: None,
            plugin_prompt: String::new(),
            plugin_results: vec![],
            plugin_index: 0,
            create_title: String::new(),
            goto_input: String::new(),
            goto_index: 0,
            message: String::new(),
            decrypted_preview: None,
            projection_root: None,
            kitty_graphics: false,
            preview_g_pending: None,
            preview_scroll: 0,
            preview_max_scroll: 0,
            preview_viewport_height: 1,
            preview_image_cache_key: None,
            preview_note_id: None,
            preview_markdown: String::new(),
            preview_images: vec![],
            preview_inner: Rect::default(),
            active_kitty_ids: vec![],
            loaded_kitty_ids: BTreeSet::new(),
            sort_descending: false,
        }
    }

    pub fn scroll_preview_by(&mut self, amount: isize) {
        self.preview_scroll = if amount.is_negative() {
            self.preview_scroll.saturating_sub(amount.unsigned_abs())
        } else {
            self.preview_scroll
                .saturating_add(amount.unsigned_abs())
                .min(self.preview_max_scroll)
        };
    }

    pub fn scroll_preview_to_top(&mut self) {
        self.preview_scroll = 0;
    }

    pub fn scroll_preview_to_bottom(&mut self) {
        self.preview_scroll = self.preview_max_scroll;
    }

    pub fn invalidate_preview_cache(&mut self) {
        self.preview_image_cache_key = None;
        self.preview_images.clear();
        self.preview_markdown.clear();
    }

    fn prepare_preview_markdown(&mut self, source: &str, width: u16) -> String {
        let Some((note_id, note_path)) = self
            .selected_note()
            .map(|note| (note.id.clone(), note.path.clone()))
        else {
            source.clone_into(&mut self.preview_markdown);
            self.preview_images.clear();
            self.preview_image_cache_key = None;
            self.preview_note_id = None;
            self.scroll_preview_to_top();
            return source.to_owned();
        };
        if self
            .preview_note_id
            .as_ref()
            .is_some_and(|previous| previous != &note_id)
        {
            self.scroll_preview_to_top();
        }
        self.preview_note_id = Some(note_id.clone());
        let key = (
            note_id,
            note_path.clone(),
            *blake3::hash(source.as_bytes()).as_bytes(),
            width,
        );
        if self.preview_image_cache_key.as_ref() == Some(&key) {
            return self.preview_markdown.clone();
        }
        self.preview_images.clear();
        let mut lines = Vec::new();
        for line in source.split('\n') {
            let Some((alt, image_reference)) = markdown_image_parts(line)
                .and_then(|(alt, value)| {
                    self.resolve_preview_image(&note_path, value)
                        .map(|path| (alt.to_owned(), path))
                })
                .filter(|(_, path)| path.is_file())
                .filter(|_| self.kitty_graphics)
            else {
                lines.push(line.to_owned());
                continue;
            };
            let Ok(reader) = image::ImageReader::open(&image_reference) else {
                lines.push(line.to_owned());
                continue;
            };
            let Ok(mut image) = reader.decode() else {
                lines.push(line.to_owned());
                continue;
            };
            let columns = width.saturating_sub(1).clamp(1, 72);
            let rows = (u64::from(image.height()) * u64::from(columns))
                .div_ceil(2 * u64::from(image.width()))
                .clamp(1, 10);
            let rows = u16::try_from(rows).unwrap_or(10);
            image = image.thumbnail(u32::from(columns) * 10, u32::from(rows) * 20);
            let pixel_width = image.width();
            let pixel_height = image.height();
            let mut png = Cursor::new(Vec::new());
            if image.write_to(&mut png, image::ImageFormat::Png).is_err() {
                lines.push(line.to_owned());
                continue;
            }
            let base64_png = base64::engine::general_purpose::STANDARD.encode(png.into_inner());
            let start_row = visual_line_count(&lines, width);
            let image_rows = usize::from(rows);
            self.preview_images.push(PreviewImage {
                start_row,
                id: next_kitty_image_id(),
                columns,
                rows,
                pixel_width,
                pixel_height,
                base64_png,
            });
            lines.push(format!("[Image: {alt}]"));
            lines.extend(std::iter::repeat_n(
                String::new(),
                image_rows.saturating_sub(1),
            ));
        }
        self.preview_markdown = lines.join("\n");
        self.preview_image_cache_key = Some(key);
        self.preview_markdown.clone()
    }

    fn resolve_preview_image(&self, note_path: &str, destination: &str) -> Option<PathBuf> {
        let root = self.projection_root.as_ref()?.canonicalize().ok()?;
        let destination = destination.trim().trim_matches(['<', '>']);
        if destination.is_empty() || destination.contains("://") || destination.starts_with("data:")
        {
            return None;
        }
        let requested = Path::new(destination);
        if requested.is_absolute() {
            return None;
        }
        let relative = if destination.starts_with("assets/") {
            requested.to_path_buf()
        } else {
            Path::new(note_path)
                .parent()
                .unwrap_or_else(|| Path::new(""))
                .join(requested)
        };
        let resolved = root.join(relative).canonicalize().ok()?;
        resolved.starts_with(root).then_some(resolved)
    }

    pub fn render_kitty_images(&mut self, output: &mut impl Write) -> std::io::Result<()> {
        if !self.kitty_graphics {
            for id in &self.loaded_kitty_ids {
                write!(output, "\x1b_Ga=d,d=i,i={id},q=2\x1b\\")?;
            }
            self.loaded_kitty_ids.clear();
            self.active_kitty_ids.clear();
            return output.flush();
        }

        let cached_ids = self
            .preview_images
            .iter()
            .map(|image| image.id)
            .collect::<BTreeSet<_>>();
        for id in self
            .loaded_kitty_ids
            .difference(&cached_ids)
            .copied()
            .collect::<Vec<_>>()
        {
            write!(output, "\x1b_Ga=d,d=i,i={id},q=2\x1b\\")?;
        }
        self.loaded_kitty_ids.retain(|id| cached_ids.contains(id));

        let visible_ids = self
            .preview_images
            .iter()
            .filter(|image| {
                let top = image.start_row as i128 - self.preview_scroll as i128;
                let visible_top = top.max(0);
                let cut_top = (-top).max(0).min(i128::from(image.rows));
                i128::from(image.rows)
                    .saturating_sub(cut_top)
                    .min(i128::from(self.preview_inner.height) - visible_top)
                    > 0
            })
            .map(|image| image.id)
            .collect::<BTreeSet<_>>();
        for id in std::mem::take(&mut self.active_kitty_ids) {
            if visible_ids.contains(&id) && self.loaded_kitty_ids.contains(&id) {
                self.active_kitty_ids.push(id);
            } else if self.loaded_kitty_ids.contains(&id) {
                write!(output, "\x1b_Ga=d,d=p,i={id},p={id},q=2\x1b\\")?;
            }
        }

        if !visible_ids.is_empty() {
            output.write_all(b"\x1b[s")?;
        }
        let viewport_top = usize::from(self.preview_inner.y);
        for image in &self.preview_images {
            if !visible_ids.contains(&image.id) {
                continue;
            }
            if !self.loaded_kitty_ids.contains(&image.id) {
                write_kitty_png(output, image)?;
                self.loaded_kitty_ids.insert(image.id);
            }
            let top = image.start_row as i128 - self.preview_scroll as i128;
            let row_count = i128::from(image.rows);
            let cut_top = (-top).max(0).min(row_count);
            let visible_top = top.max(0);
            let visible_rows = (row_count - cut_top)
                .min(i128::from(self.preview_inner.height) - visible_top)
                .max(0);
            if visible_rows == 0 {
                continue;
            }
            let row = viewport_top + usize::try_from(visible_top).unwrap_or_default();
            let column = usize::from(self.preview_inner.x);
            write!(output, "\x1b[{};{}H", row + 1, column + 1)?;
            let source_y = u64::from(image.pixel_height)
                * u64::try_from(cut_top).unwrap_or_default()
                / u64::from(image.rows);
            let source_height = u64::from(image.pixel_height)
                * u64::try_from(visible_rows).unwrap_or_default()
                / u64::from(image.rows);
            write_kitty_placement(
                output,
                image,
                u32::try_from(source_y).unwrap_or_default(),
                u32::try_from(source_height).unwrap_or(image.pixel_height),
                u16::try_from(visible_rows).unwrap_or(image.rows),
            )?;
            if !self.active_kitty_ids.contains(&image.id) {
                self.active_kitty_ids.push(image.id);
            }
        }
        if !visible_ids.is_empty() {
            output.write_all(b"\x1b[u")?;
        }
        output.flush()
    }

    pub fn active_sort_field(&self) -> &str {
        let view = self
            .behavior
            .views
            .iter()
            .find(|view| view.id == self.active_view);
        view.and_then(|view| {
            self.active_subview
                .as_deref()
                .and_then(|id| view.subviews.iter().find(|subview| subview.id == id))
                .and_then(|subview| subview.sort_field.as_deref())
                .or(view.sort_field.as_deref())
        })
        .unwrap_or("created")
    }

    pub fn visible_notes(&self) -> Vec<&Note> {
        let mut notes = self.query_notes(self.selected_tags.clone());
        if self.sort_descending {
            // Reverse each priority group without moving `index: true` items
            // below ordinary notes.
            let indexed = notes
                .iter()
                .take_while(|note| {
                    matches!(
                        note.frontmatter.get("index"),
                        Some(FrontmatterValue::Bool(true))
                    )
                })
                .count();
            notes[..indexed].reverse();
            notes[indexed..].reverse();
        }
        notes
    }

    fn query_notes(&self, tags: BTreeSet<String>) -> Vec<&Note> {
        self.behavior
            .query(
                &self.notes,
                &Query {
                    view: self.active_view.clone(),
                    subview: self.active_subview.clone(),
                    title: (!self.search.is_empty()).then(|| self.search.clone()),
                    tags,
                    limit: None,
                },
            )
            .unwrap_or_default()
    }

    pub fn selected_note(&self) -> Option<&Note> {
        self.visible_notes().get(self.selected_index()?).copied()
    }

    #[must_use]
    pub fn selected_note_ids(&self) -> Vec<NoteId> {
        let mut ids = self.selected_notes.clone();
        if ids.is_empty()
            && let Some(note) = self.selected_note()
        {
            ids.insert(note.id.clone());
        }
        ids.into_iter().collect()
    }

    pub fn toggle_selected_note(&mut self) {
        if self.pane == Pane::Tags {
            self.toggle_highlighted_tag();
            return;
        }
        if let Some(note) = self.selected_note().cloned() {
            if !self.selected_notes.remove(&note.id) {
                self.selected_notes.insert(note.id);
            }
            self.select_next();
        }
    }

    pub fn clear_selected_notes(&mut self) {
        self.selected_notes.clear();
    }

    #[must_use]
    pub fn tag_picker_choices(&self) -> Vec<String> {
        let mut tags = BTreeSet::new();
        for note in &self.notes {
            tags.extend(note_tags(note));
        }
        tags.extend(self.tag_picker_tags.iter().cloned());
        tags.into_iter().collect()
    }

    pub fn toggle_tag_picker_tag(&mut self) {
        if let Some(tag) = self
            .tag_picker_choices()
            .get(self.tag_picker_index)
            .cloned()
            && !self.tag_picker_tags.remove(&tag)
        {
            self.tag_picker_tags.insert(tag);
        }
    }

    pub fn selected_tags_for_picker(&mut self) {
        let ids = self.selected_note_ids();
        self.tag_picker_tags = self
            .notes
            .iter()
            .filter(|note| ids.contains(&note.id))
            .flat_map(note_tags)
            .collect();
        self.tag_picker_index = 0;
    }

    pub fn apply_tag_picker(&mut self) -> Vec<Note> {
        let ids = self.selected_note_ids();
        let tags = self.tag_picker_tags.clone();
        self.notes
            .iter_mut()
            .filter(|note| ids.contains(&note.id))
            .map(|note| {
                note.frontmatter.insert(
                    "tags".into(),
                    FrontmatterValue::Sequence(
                        tags.iter().cloned().map(FrontmatterValue::String).collect(),
                    ),
                );
                note.path = xo_core::projection::canonical_note_path(&note.id, &note.frontmatter);
                note.clone()
            })
            .collect()
    }
    pub fn selected_index(&self) -> Option<usize> {
        let len = self.visible_notes().len();
        (len > 0).then(|| self.selected.min(len - 1))
    }
    pub fn focus_right(&mut self) {
        self.pane = match self.pane {
            Pane::Tags => Pane::Notes,
            Pane::Notes | Pane::Preview => Pane::Preview,
        };
    }
    pub fn focus_left(&mut self) {
        self.pane = match self.pane {
            Pane::Tags => Pane::Tags,
            Pane::Notes if self.tags_visible => Pane::Tags,
            Pane::Notes | Pane::Preview => Pane::Notes,
        };
    }
    pub fn toggle_tags_visible(&mut self) {
        self.tags_visible = !self.tags_visible;
        if !self.tags_visible && self.pane == Pane::Tags {
            self.pane = Pane::Notes;
        }
    }
    pub fn select_next(&mut self) {
        let len = self.visible_notes().len();
        if len > 0 {
            self.selected = (self.selected + 1).min(len - 1);
            self.decrypted_preview = None;
        }
    }
    pub fn select_previous(&mut self) {
        self.selected = self.selected.saturating_sub(1);
        self.decrypted_preview = None;
    }
    #[must_use]
    pub fn all_note_tags(&self) -> Vec<String> {
        self.notes
            .iter()
            .flat_map(note_tags)
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect()
    }

    pub fn available_tags(&self) -> Vec<(String, usize)> {
        let mut tags = BTreeSet::new();
        for note in self.query_notes(BTreeSet::new()) {
            for tag in note_tags(note) {
                tags.insert(tag);
            }
        }
        tags.extend(self.selected_tags.iter().cloned());
        tags.into_iter()
            .map(|tag| {
                let mut filters = self.selected_tags.clone();
                filters.insert(tag.clone());
                let count = self.query_notes(filters).len();
                (tag, count)
            })
            .collect()
    }
    pub fn select_next_tag(&mut self) {
        let last = self.available_tags().len().saturating_sub(1);
        self.tag_index = (self.tag_index + 1).min(last);
    }
    pub fn select_previous_tag(&mut self) {
        self.tag_index = self.tag_index.saturating_sub(1);
    }
    pub fn toggle_highlighted_tag(&mut self) {
        if let Some((tag, _)) = self.available_tags().get(self.tag_index).cloned() {
            self.toggle_tag(&tag);
        }
    }
    pub fn set_view(&mut self, id: &str) {
        id.clone_into(&mut self.active_view);
        let view = self.behavior.views.iter().find(|view| view.id == id);
        self.active_subview = view
            .and_then(|view| view.subviews.first())
            .map(|subview| subview.id.clone());
        self.selected = 0;
        self.tag_index = 0;
        self.tags_visible = view.is_none_or(|view| view.show_tags);
        if !self.tags_visible && self.pane == Pane::Tags {
            self.pane = Pane::Notes;
        }
    }
    pub fn set_subview(&mut self, id: Option<String>) {
        self.active_subview = id;
        self.selected = 0;
    }

    pub fn cycle_subview(&mut self, forward: bool) -> bool {
        let Some(view) = self
            .behavior
            .views
            .iter()
            .find(|view| view.id == self.active_view)
        else {
            return false;
        };
        if view.subviews.is_empty() {
            return false;
        }
        let current = self
            .active_subview
            .as_ref()
            .and_then(|id| view.subviews.iter().position(|subview| &subview.id == id));
        let next = if forward {
            current.map_or(0, |index| (index + 1) % view.subviews.len())
        } else {
            current.map_or(view.subviews.len() - 1, |index| {
                index.checked_sub(1).unwrap_or(view.subviews.len() - 1)
            })
        };
        self.set_subview(Some(view.subviews[next].id.clone()));
        true
    }

    pub fn subview_header(&self) -> String {
        let Some(view) = self
            .behavior
            .views
            .iter()
            .find(|view| view.id == self.active_view)
        else {
            return String::new();
        };
        if view.subviews.is_empty() {
            return String::new();
        }
        view.subviews
            .iter()
            .map(|subview| {
                if self.active_subview.as_deref() == Some(subview.id.as_str()) {
                    format!("[{}]", subview.name)
                } else {
                    subview.name.clone()
                }
            })
            .collect::<Vec<_>>()
            .join(" · ")
    }

    pub fn main_view_choices(&self) -> Vec<ViewChoice> {
        let mut used = BTreeSet::new();
        self.behavior
            .views
            .iter()
            .enumerate()
            .map(|(index, view)| {
                let candidates = view
                    .key
                    .iter()
                    .flat_map(|key| key.chars())
                    .chain(view.name.chars())
                    .chain(view.id.chars())
                    .chain("abcdefghijklmnopqrstuvwxyz0123456789".chars())
                    .chain((33_u8..=126).map(char::from));
                let key = candidates
                    .map(|candidate| candidate.to_ascii_lowercase())
                    .find(|candidate| !candidate.is_whitespace() && used.insert(*candidate))
                    .unwrap_or_else(|| {
                        let offset = u32::try_from(index).unwrap_or(0);
                        char::from_u32(0xe000_u32.saturating_add(offset)).unwrap_or('?')
                    });
                ViewChoice {
                    label: view.name.clone(),
                    view: view.id.clone(),
                    subview: None,
                    navigation_key: key.to_string(),
                    prefix: key.to_string(),
                }
            })
            .collect()
    }

    pub fn choose_main_view(&mut self) -> bool {
        if let Some(choice) = self.main_view_choices().get(self.goto_index).cloned() {
            self.set_view(&choice.view);
            return true;
        }
        false
    }

    pub fn choose_main_view_key(&mut self, key: char) -> bool {
        let key = key.to_ascii_lowercase();
        if let Some(choice) = self
            .main_view_choices()
            .into_iter()
            .find(|choice| choice.navigation_key.starts_with(key))
        {
            self.set_view(&choice.view);
            return true;
        }
        false
    }

    pub fn goto_choices(&self) -> Vec<ViewChoice> {
        let mut choices = self
            .behavior
            .views
            .iter()
            .flat_map(|view| {
                let mut choices = vec![ViewChoice {
                    label: view.name.clone(),
                    view: view.id.clone(),
                    subview: None,
                    navigation_key: view.id.to_lowercase(),
                    prefix: String::new(),
                }];
                choices.extend(view.subviews.iter().map(|subview| ViewChoice {
                    label: format!("{} / {}", view.name, subview.name),
                    view: view.id.clone(),
                    subview: Some(subview.id.clone()),
                    navigation_key: subview.id.to_lowercase(),
                    prefix: String::new(),
                }));
                choices
            })
            .collect::<Vec<_>>();
        for index in 0..choices.len() {
            let duplicate = choices.iter().enumerate().any(|(other_index, other)| {
                index != other_index && other.navigation_key == choices[index].navigation_key
            });
            if duplicate && choices[index].subview.is_some() {
                choices[index].navigation_key =
                    format!("{}/{}", choices[index].view, choices[index].navigation_key);
            }
        }
        let keys = choices
            .iter()
            .map(|choice| choice.navigation_key.clone())
            .collect::<Vec<_>>();
        for (index, choice) in choices.iter_mut().enumerate() {
            choice.prefix = shortest_unique_prefix(&keys, index);
        }
        let input = self.goto_input.to_lowercase();
        choices.retain(|choice| choice.prefix.starts_with(&input));
        choices
    }

    pub fn choose_goto(&mut self) -> bool {
        if let Some(choice) = self.goto_choices().get(self.goto_index).cloned() {
            self.set_view(&choice.view);
            self.set_subview(choice.subview);
            return true;
        }
        false
    }

    pub fn goto_is_unambiguous(&self) -> bool {
        !self.goto_input.is_empty() && self.goto_choices().len() == 1
    }
    pub fn toggle_tag(&mut self, tag: &str) {
        if !self.selected_tags.remove(tag) {
            self.selected_tags.insert(tag.to_owned());
        }
        self.selected = 0;
        self.tag_index = self
            .available_tags()
            .iter()
            .position(|(candidate, _)| candidate == tag)
            .unwrap_or(0);
    }
    pub fn toggle_sort(&mut self) {
        self.sort_descending = !self.sort_descending;
    }

    pub fn add_note(&mut self, note: Note) {
        let id = note.id.clone();
        self.notes.push(note);
        self.selected = self
            .visible_notes()
            .iter()
            .position(|note| note.id == id)
            .unwrap_or(0);
    }

    pub fn replace_selected(&mut self, frontmatter: Frontmatter, body: String) -> Option<Note> {
        let id = self.selected_note()?.id.clone();
        let note = self.notes.iter_mut().find(|note| note.id == id)?;
        note.frontmatter = frontmatter;
        note.body = body;
        note.path = xo_core::projection::canonical_note_path(&note.id, &note.frontmatter);
        let changed = note.clone();
        self.decrypted_preview = None;
        Some(changed)
    }

    pub fn delete_selected(&mut self) -> Option<Note> {
        let id = self.selected_note()?.id.clone();
        let index = self.notes.iter().position(|note| note.id == id)?;
        let note = self.notes.remove(index);
        self.deleted.insert(id, note.clone());
        self.selected = self.selected.saturating_sub(1);
        Some(note)
    }

    pub fn restore(&mut self, id: &NoteId) -> Option<Note> {
        let note = self.deleted.remove(id)?;
        self.notes.push(note.clone());
        Some(note)
    }

    pub fn clear_search(&mut self) {
        self.search.clear();
        self.selected = 0;
        self.mode = Mode::Normal;
    }

    #[must_use]
    pub fn selected_tui_action(&self) -> Option<String> {
        self.matching_tui_actions().get(self.action_index).cloned()
    }

    pub fn matching_tui_actions(&self) -> Vec<String> {
        let needle = self.action_query.to_lowercase();
        if needle.starts_with("goto_view ") {
            return vec![self.action_query.clone()];
        }
        let mut actions = ACTION_NAMES
            .iter()
            .filter(|name| name.contains(&needle) || fuzzy(name, &needle).is_some())
            .map(|name| (*name).to_owned())
            .collect::<Vec<_>>();
        if !needle.is_empty() {
            actions.extend(
                ACTION_ALIASES
                    .iter()
                    .filter(|(alias, _)| alias.contains(&needle))
                    .map(|(alias, _)| (*alias).to_owned()),
            );
        }
        for action in &self.behavior.actions {
            if !ACTION_NAMES.contains(&action.id.as_str())
                && (action.id.contains(&needle) || fuzzy(&action.id, &needle).is_some())
                && (self
                    .selected_note()
                    .is_some_and(|note| action.predicate.matches(note))
                    || (self.selected_note().is_none()
                        && action.plugin.is_some()
                        && action.predicate == xo_core::behavior::Predicate::Always))
            {
                actions.push(action.id.clone());
            }
        }
        actions.sort_by_key(|name| {
            (
                name != &needle,
                std::cmp::Reverse(fuzzy(name, &needle).unwrap_or_default()),
            )
        });
        actions.dedup();
        actions
    }

    pub fn goto_view_path(&mut self, target: &str) -> bool {
        let (view_id, subview_id) = target
            .split_once('/')
            .map_or((target, None), |(view, subview)| (view, Some(subview)));
        let Some(view) = self.behavior.views.iter().find(|view| view.id == view_id) else {
            self.message = format!("unknown view {view_id:?}");
            return false;
        };
        if let Some(subview_id) = subview_id
            && !view.subviews.iter().any(|subview| subview.id == subview_id)
        {
            self.message = format!("unknown subview {view_id}/{subview_id}");
            return false;
        }
        self.set_view(view_id);
        if let Some(subview_id) = subview_id {
            self.set_subview(Some(subview_id.to_owned()));
        }
        true
    }

    pub fn matching_actions(&self) -> Vec<&xo_core::behavior::ActionDescriptor> {
        let note = self.selected_note();
        let needle = self.action_query.to_lowercase();
        let mut actions = self
            .behavior
            .actions
            .iter()
            .filter(|action| {
                note.is_some_and(|note| action.predicate.matches(note))
                    || (note.is_none()
                        && action.plugin.is_some()
                        && action.predicate == xo_core::behavior::Predicate::Always)
            })
            .filter(|action| {
                fuzzy(&format!("{} {}", action.id, action.description), &needle).is_some()
            })
            .collect::<Vec<_>>();
        actions.sort_by_key(|action| {
            std::cmp::Reverse(
                fuzzy(&format!("{} {}", action.id, action.description), &needle)
                    .unwrap_or_default(),
            )
        });
        actions
    }

    pub fn run_action(&mut self, id: &str) -> Result<Note> {
        if self
            .behavior
            .actions
            .iter()
            .find(|action| action.id == id)
            .is_some_and(|action| action.plugin.is_some())
        {
            bail!("action {id} requires its native host plugin");
        }
        let note_id = self.selected_note().context("no selected note")?.id.clone();
        let note = self
            .notes
            .iter_mut()
            .find(|note| note.id == note_id)
            .context("selected note disappeared")?;
        let now = xo_core::timestamp::format(xo_core::timestamp::now_local()?)?;
        self.behavior.apply_action(note, id, &now)?;
        Ok(note.clone())
    }

    pub fn preview(&self, passphrase: Option<&str>) -> Result<String> {
        let note = self.selected_note().context("no selected note")?;
        let body = if encryption::is_encrypted(&note.body) {
            encryption::decrypt(
                note.id.as_str(),
                passphrase.context("encrypted note is locked")?,
                &note.body,
            )?
        } else {
            note.body.clone()
        };
        let mut visible = note.clone();
        visible.body = xo_core::steel_blocks::render_steel_blocks(&body, &note.id, &self.notes);
        Ok(xo_core::markdown::render(
            &visible.frontmatter,
            &visible.body,
        )?)
    }

    pub fn unlock_preview(&mut self, passphrase: &str) -> Result<()> {
        self.decrypted_preview = Some(Zeroizing::new(self.preview(Some(passphrase))?));
        Ok(())
    }

    pub fn edit_encrypted_with(
        &mut self,
        passphrase: &str,
        program: &OsStr,
        args: &[&OsStr],
    ) -> Result<Note> {
        let note = self.selected_note().context("no selected note")?.clone();
        let plaintext = Zeroizing::new(encryption::decrypt(
            note.id.as_str(),
            passphrase,
            &note.body,
        )?);
        let document = Zeroizing::new(xo_core::markdown::render(&note.frontmatter, &plaintext)?);
        let edited = Zeroizing::new(external_edit_with(program, args, document.as_bytes())?);
        let parsed = xo_core::markdown::parse(std::str::from_utf8(&edited)?)?;
        let created = match note.frontmatter.get("created") {
            Some(FrontmatterValue::String(value)) => value.clone(),
            _ => anyhow::bail!("encrypted note has no creation timestamp"),
        };
        let frontmatter = required_frontmatter(
            parsed.frontmatter.unwrap_or_default(),
            note.id.as_str(),
            &created,
        );
        let plaintext = Zeroizing::new(parsed.body);
        let encrypted = encryption::encrypt(note.id.as_str(), passphrase, &plaintext)?;
        self.replace_selected(frontmatter, encrypted)
            .context("selected note disappeared")
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ViewChoice {
    pub label: String,
    pub view: String,
    pub subview: Option<String>,
    pub navigation_key: String,
    pub prefix: String,
}

fn shortest_unique_prefix(keys: &[String], index: usize) -> String {
    let key = &keys[index];
    for length in 1..=key.chars().count() {
        let prefix = key.chars().take(length).collect::<String>();
        if keys
            .iter()
            .enumerate()
            .all(|(other_index, other)| other_index == index || !other.starts_with(&prefix))
        {
            return prefix;
        }
    }
    key.clone()
}

pub fn required_frontmatter(frontmatter: Frontmatter, id: &str, created: &str) -> Frontmatter {
    xo_core::markdown::required_frontmatter(frontmatter, id, created)
}

fn note_tags(note: &Note) -> Vec<String> {
    match note.frontmatter.get("tags") {
        Some(FrontmatterValue::Sequence(values)) => values
            .iter()
            .filter_map(|value| match value {
                FrontmatterValue::String(value) => Some(value.clone()),
                _ => None,
            })
            .collect(),
        Some(FrontmatterValue::String(value)) => value
            .split(',')
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_owned)
            .collect(),
        _ => vec![],
    }
}

pub fn external_edit_with(program: &OsStr, args: &[&OsStr], initial: &[u8]) -> Result<Vec<u8>> {
    external_edit_with_suffix(program, args, initial, ".xo.md")
}

pub fn external_edit_with_suffix(
    program: &OsStr,
    args: &[&OsStr],
    initial: &[u8],
    suffix: &str,
) -> Result<Vec<u8>> {
    let mut file = TempFileBuilder::new()
        .suffix(suffix)
        .tempfile()
        .context("create secure editor file")?;
    file.write_all(initial)?;
    file.flush()?;
    let status = Command::new(program)
        .args(args)
        .arg(file.path())
        .status()
        .context("start external editor")?;
    if !status.success() {
        bail!("external editor exited with {status}");
    }
    std::fs::read(file.path()).context("read edited temporary file")
}

fn fuzzy(haystack: &str, needle: &str) -> Option<usize> {
    if needle.is_empty() {
        return Some(0);
    }
    let mut score = 0;
    let mut chars = needle.chars();
    let mut target = chars.next()?;
    for (index, value) in haystack.to_lowercase().chars().enumerate() {
        if value == target {
            score += 100usize.saturating_sub(index);
            match chars.next() {
                Some(next) => target = next,
                None => return Some(score),
            }
        }
    }
    None
}

fn highlighted_markdown(source: &str) -> Text<'static> {
    let mut frontmatter = false;
    let mut fenced_code = false;
    let lines = source
        .split('\n')
        .map(|line| {
            if line == "---" {
                frontmatter = !frontmatter;
                return Line::from(Span::styled(
                    line.to_owned(),
                    Style::default()
                        .fg(Color::Magenta)
                        .add_modifier(Modifier::BOLD),
                ));
            }
            if frontmatter {
                if let Some((key, value)) = line.split_once(':') {
                    return Line::from(vec![
                        Span::styled(
                            format!("{key}:"),
                            Style::default()
                                .fg(Color::Cyan)
                                .add_modifier(Modifier::BOLD),
                        ),
                        Span::styled(value.to_owned(), Style::default().fg(Color::Yellow)),
                    ]);
                }
                return Line::from(Span::styled(
                    line.to_owned(),
                    Style::default().fg(Color::Yellow),
                ));
            }
            if line.trim_start().starts_with("```") {
                fenced_code = !fenced_code;
                return Line::from(Span::styled(
                    line.to_owned(),
                    Style::default().fg(Color::Blue),
                ));
            }
            let style = if fenced_code {
                Style::default().fg(Color::Blue)
            } else if line.starts_with('#') {
                Style::default()
                    .fg(Color::Green)
                    .add_modifier(Modifier::BOLD)
            } else if line.starts_with('>') {
                Style::default().fg(Color::DarkGray)
            } else if line.contains("](") || line.contains("[[") {
                Style::default().fg(Color::Cyan)
            } else {
                Style::default()
            };
            Line::from(Span::styled(line.to_owned(), style))
        })
        .collect::<Vec<_>>();
    Text::from(lines)
}

fn markdown_image_parts(line: &str) -> Option<(&str, &str)> {
    let line = line.trim();
    let (alt, destination) = line.strip_prefix("![")?.split_once("](")?;
    let destination = destination.strip_suffix(')')?;
    (!destination.is_empty() && !destination.contains(')')).then_some((alt, destination))
}

fn visual_line_count(lines: &[String], width: u16) -> usize {
    let width = usize::from(width.max(1));
    lines
        .iter()
        .map(|line| {
            let mut rows = 1;
            let mut current_width = 0;
            for word in line.split_whitespace() {
                let word_width = Line::from(word).width();
                if word_width > width {
                    if current_width > 0 {
                        rows += 1;
                    }
                    rows += word_width.saturating_sub(1) / width;
                    current_width = match word_width % width {
                        0 => width,
                        remainder => remainder,
                    };
                } else if current_width == 0 {
                    current_width = word_width;
                } else if current_width + 1 + word_width <= width {
                    current_width += 1 + word_width;
                } else {
                    rows += 1;
                    current_width = word_width;
                }
            }
            rows
        })
        .sum()
}

static NEXT_KITTY_IMAGE_ID: AtomicU32 = AtomicU32::new(1);

fn next_kitty_image_id() -> u32 {
    ((std::process::id() & 0x000f_ffff) << 12)
        | (NEXT_KITTY_IMAGE_ID.fetch_add(1, Ordering::Relaxed) & 0x0000_0fff)
}

fn write_kitty_png(output: &mut impl Write, image: &PreviewImage) -> std::io::Result<()> {
    const CHUNK_SIZE: usize = 4096;
    let chunks = image.base64_png.as_bytes().chunks(CHUNK_SIZE);
    let chunk_count = chunks.len();
    for (index, chunk) in chunks.enumerate() {
        let more = usize::from(index + 1 < chunk_count);
        if index == 0 {
            write!(output, "\x1b_Ga=t,f=100,t=d,i={},q=2,m={more};", image.id)?;
        } else {
            write!(output, "\x1b_Gm={more};")?;
        }
        output.write_all(chunk)?;
        output.write_all(b"\x1b\\")?;
    }
    Ok(())
}

fn write_kitty_placement(
    output: &mut impl Write,
    image: &PreviewImage,
    source_y: u32,
    source_height: u32,
    visible_rows: u16,
) -> std::io::Result<()> {
    write!(
        output,
        "\x1b_Ga=p,i={},p={},x=0,y={source_y},w={},h={source_height},c={},r={visible_rows},C=1,q=2;\x1b\\",
        image.id, image.id, image.pixel_width, image.columns
    )
}

pub fn kitty_graphics_available() -> bool {
    let term = std::env::var("TERM").unwrap_or_default();
    let program = std::env::var("TERM_PROGRAM").unwrap_or_default();
    term.contains("kitty")
        || term.contains("wezterm")
        || term.contains("ghostty")
        || matches!(
            program.as_str(),
            "WezTerm" | "WezTerm-mux" | "ghostty" | "iTerm.app" | "WarpTerminal" | "Konsole"
        )
        || ["KITTY_WINDOW_ID", "WEZTERM_PANE", "GHOSTTY_RESOURCES_DIR"]
            .iter()
            .any(|variable| std::env::var_os(variable).is_some())
}

#[allow(clippy::too_many_lines)]
pub fn render(frame: &mut Frame<'_>, app: &mut App) {
    app.preview_inner = Rect::default();
    let has_input = matches!(
        app.mode,
        Mode::Search
            | Mode::CreateTitle
            | Mode::CreateEncryptedTitle
            | Mode::Goto
            | Mode::ViewPicker
            | Mode::ActionPicker
            | Mode::ItemActionPicker
            | Mode::TagPicker
            | Mode::CaptureUrl
            | Mode::PluginInput
            | Mode::PluginResults
    );
    let input_height = match app.mode {
        Mode::Goto => u16::try_from((app.goto_choices().len() + 3).clamp(4, 10)).unwrap_or(10),
        Mode::ViewPicker => {
            u16::try_from((app.main_view_choices().len() + 2).clamp(3, 10)).unwrap_or(10)
        }
        Mode::PluginResults => {
            u16::try_from((app.plugin_results.len() + 2).clamp(3, 9)).unwrap_or(9)
        }
        Mode::ActionPicker => {
            u16::try_from((app.matching_tui_actions().len() + 3).clamp(4, 12)).unwrap_or(12)
        }
        Mode::TagPicker => {
            u16::try_from((app.tag_picker_choices().len() + 3).clamp(4, 12)).unwrap_or(12)
        }
        _ => 3,
    };
    let vertical = Layout::default()
        .direction(Direction::Vertical)
        .constraints(if has_input {
            vec![
                Constraint::Length(1),
                Constraint::Length(input_height),
                Constraint::Min(1),
                Constraint::Length(1),
            ]
        } else {
            vec![
                Constraint::Length(1),
                Constraint::Min(1),
                Constraint::Length(1),
            ]
        })
        .split(frame.area());
    let view_name = app
        .behavior
        .views
        .iter()
        .find(|view| view.id == app.active_view)
        .map_or(app.active_view.as_str(), |view| view.name.as_str());
    let subviews = app.subview_header();
    let header = if app.mode == Mode::Clients {
        format!("xo {} · Connected clients", xo_core::version::VERSION)
    } else if subviews.is_empty() {
        format!("xo {} · {}", xo_core::version::VERSION, view_name)
    } else {
        format!(
            "xo {} · {} · {}",
            xo_core::version::VERSION,
            view_name,
            subviews
        )
    };
    frame.render_widget(
        Paragraph::new(header).style(
            Style::default()
                .fg(Color::Cyan)
                .add_modifier(Modifier::BOLD),
        ),
        vertical[0],
    );
    let key = |action: &str| app.keymap.footer_key(action);
    let mut footer = if app.mode == Mode::Clients {
        format!(
            "[{}/{}] select · connected clients are managed by xo-syncd · [Esc] close",
            key("cursor_down"),
            key("cursor_up")
        )
    } else {
        format!(
            "[{}] actions · [{}] views · [{}] search · [{}] edit · [{}] create · [{}] delete · [{}] quit",
            key("action_picker"),
            key("open_view_picker"),
            key("open_search"),
            key("edit_item"),
            key("create_item"),
            key("delete_item"),
            key("quit")
        )
    };
    if app.pane == Pane::Preview && app.mode == Mode::Normal {
        footer.push_str(" · [j/k] scroll · [gg/G] top/end · [Ctrl-u/d] page");
    }
    if app.message.starts_with("Notice:") {
        footer.clone_from(&app.message);
    } else if !app.message.is_empty() {
        footer.push_str(" · ");
        footer.push_str(&app.message);
    }
    let footer_style = if app.message.starts_with("Notice:") {
        Style::default()
            .fg(Color::Yellow)
            .add_modifier(Modifier::BOLD)
    } else {
        Style::default().fg(Color::White)
    };
    frame.render_widget(
        Paragraph::new(footer).style(footer_style),
        vertical[vertical.len() - 1],
    );
    if has_input {
        let (title, value) = match app.mode {
            Mode::Search => (
                "Filter notes · Enter apply · Esc close",
                format!("/{}", app.search),
            ),
            Mode::CreateTitle => (
                "New item title · Enter create and edit · Esc cancel",
                format!("Title: {}", app.create_title),
            ),
            Mode::CreateEncryptedTitle => (
                "New encrypted item title · Enter create and edit · Esc cancel",
                format!("Title: {}", app.create_title),
            ),
            Mode::Goto => {
                let choices = app.goto_choices();
                let menu = choices
                    .iter()
                    .enumerate()
                    .map(|(index, choice)| {
                        format!(
                            "{} [{}] {}",
                            if index == app.goto_index { "→" } else { " " },
                            choice.prefix,
                            choice.label
                        )
                    })
                    .collect::<Vec<_>>()
                    .join("\n");
                (
                    "Goto view · type shown prefix · Enter apply · Esc close",
                    format!("g{}\n{menu}", app.goto_input),
                )
            }
            Mode::ViewPicker => {
                let menu = app
                    .main_view_choices()
                    .iter()
                    .enumerate()
                    .map(|(index, choice)| {
                        format!(
                            "{} [{}] {}",
                            if index == app.goto_index { "→" } else { " " },
                            choice.navigation_key,
                            choice.label
                        )
                    })
                    .collect::<Vec<_>>()
                    .join("\n");
                ("Switch view · key or ↑/↓ and Enter · Esc close", menu)
            }
            Mode::ActionPicker => {
                let matches = app.matching_tui_actions();
                let start = app.action_index.saturating_sub(7);
                let menu = matches
                    .iter()
                    .enumerate()
                    .skip(start)
                    .take(8)
                    .map(|(index, action)| {
                        format!(
                            "{} {action}",
                            if index == app.action_index {
                                "→"
                            } else {
                                " "
                            }
                        )
                    })
                    .collect::<Vec<_>>()
                    .join("\n");
                (
                    "Action picker · type to filter · Tab complete · Enter run · Esc close",
                    format!(":{}\n{menu}", app.action_query),
                )
            }
            Mode::ItemActionPicker => {
                let selected = app
                    .matching_actions()
                    .first()
                    .map_or("no matching action", |action| action.description.as_str());
                (
                    "Run item action · Enter apply · Esc close",
                    format!(">{}  → {selected}", app.action_query),
                )
            }
            Mode::TagPicker => {
                let menu = app
                    .tag_picker_choices()
                    .iter()
                    .enumerate()
                    .map(|(index, tag)| {
                        format!(
                            "{} [{}] {tag}",
                            if index == app.tag_picker_index {
                                "▶"
                            } else {
                                " "
                            },
                            if app.tag_picker_tags.contains(tag) {
                                "x"
                            } else {
                                " "
                            },
                        )
                    })
                    .collect::<Vec<_>>()
                    .join("\n");
                (
                    "Manage tags · Space toggle · Enter apply · Esc cancel",
                    menu,
                )
            }
            Mode::CaptureUrl => (
                "Capture URL · Enter fetch · Esc cancel",
                format!("URL: {}", app.capture_url),
            ),
            Mode::PluginInput => (
                "Steel plugin · Enter run · Esc cancel",
                format!("{}: {}", app.plugin_prompt, app.plugin_input),
            ),
            Mode::PluginResults => {
                let choices = app
                    .plugin_results
                    .iter()
                    .enumerate()
                    .map(|(index, choice)| {
                        format!(
                            "{} [{}] {}",
                            if index == app.plugin_index {
                                "→"
                            } else {
                                " "
                            },
                            index + 1,
                            choice.label
                        )
                    })
                    .collect::<Vec<_>>()
                    .join("\n");
                (
                    "Plugin results · 1-9 select · Enter add · Esc cancel",
                    choices,
                )
            }
            _ => unreachable!(),
        };
        frame.render_widget(
            Paragraph::new(value).block(Block::default().title(title).borders(Borders::ALL)),
            vertical[1],
        );
    }
    let content_area = vertical[usize::from(has_input) + 1];
    if app.mode == Mode::Clients {
        render_clients(frame, app, content_area);
        return;
    }
    let pane_constraints = if app.tags_visible {
        vec![
            Constraint::Percentage(22),
            Constraint::Percentage(35),
            Constraint::Percentage(43),
        ]
    } else {
        vec![Constraint::Percentage(45), Constraint::Percentage(55)]
    };
    let panes = Layout::default()
        .direction(Direction::Horizontal)
        .constraints(pane_constraints)
        .split(content_area);
    let notes_pane = usize::from(app.tags_visible);
    let preview_pane = notes_pane + 1;
    let selected = Style::default()
        .fg(Color::Yellow)
        .add_modifier(Modifier::BOLD);
    if app.tags_visible {
        let available_tags = app.available_tags();
        let tags = if available_tags.is_empty() {
            vec![ListItem::new("  No tags")]
        } else {
            available_tags
                .iter()
                .enumerate()
                .map(|(index, (tag, count))| {
                    let highlighted = app.pane == Pane::Tags && index == app.tag_index;
                    ListItem::new(format!(
                        "{} [{}] {} ({count})",
                        if highlighted { "▶" } else { " " },
                        if app.selected_tags.contains(tag) {
                            "x"
                        } else {
                            " "
                        },
                        tag,
                    ))
                    .style(
                        if highlighted || app.selected_tags.contains(tag) {
                            selected
                        } else {
                            Style::default()
                        },
                    )
                })
                .collect::<Vec<_>>()
        };
        frame.render_widget(
            List::new(tags).block(
                Block::default()
                    .title(format!("Tags · {} selected", app.selected_tags.len()))
                    .borders(Borders::ALL)
                    .border_style(if app.pane == Pane::Tags {
                        selected
                    } else {
                        Style::default()
                    }),
            ),
            panes[0],
        );
    }
    let selected_index = app.selected_index();
    let sort_field = app.active_sort_field();
    let visible_notes = app.visible_notes();
    let year_counts = visible_notes
        .iter()
        .fold(BTreeMap::new(), |mut counts, note| {
            let year = xo_core::behavior::sort_year(note, sort_field)
                .unwrap_or_else(|| "No year".to_owned());
            *counts.entry(year).or_insert(0_usize) += 1;
            counts
        });
    let mut previous_year = None;
    let mut note_items = Vec::new();
    let mut selected_row = None;
    for (index, note) in visible_notes.iter().enumerate() {
        let year =
            xo_core::behavior::sort_year(note, sort_field).unwrap_or_else(|| "No year".to_owned());
        if previous_year.as_deref() != Some(year.as_str()) {
            note_items.push(
                ListItem::new(format!(
                    "  ── {year} ({}) ──",
                    year_counts.get(&year).copied().unwrap_or_default()
                ))
                .style(
                    Style::default()
                        .fg(Color::Cyan)
                        .add_modifier(Modifier::BOLD),
                ),
            );
            previous_year = Some(year);
        }
        let title = match note.frontmatter.get("title") {
            Some(FrontmatterValue::String(value)) => value.clone(),
            _ => note.id.to_string(),
        };
        if Some(index) == selected_index {
            selected_row = Some(note_items.len());
        }
        let marked = app.selected_notes.contains(&note.id);
        let selection_marker = if app.selected_notes.is_empty() {
            String::new()
        } else if marked {
            "[x] ".to_owned()
        } else {
            "[ ] ".to_owned()
        };
        note_items.push(
            ListItem::new(format!(
                "{}{}{}",
                if Some(index) == selected_index {
                    "▶ "
                } else {
                    "  "
                },
                selection_marker,
                title,
            ))
            .style(if Some(index) == selected_index || marked {
                selected
            } else {
                Style::default()
            }),
        );
    }
    let mut list_state = ListState::default().with_selected(selected_row);
    frame.render_stateful_widget(
        List::new(note_items).block(
            Block::default()
                .title(format!("Notes · {} visible", visible_notes.len()))
                .borders(Borders::ALL)
                .border_style(if app.pane == Pane::Notes {
                    selected
                } else {
                    Style::default()
                }),
        ),
        panes[notes_pane],
        &mut list_state,
    );
    let right_block = Block::default()
        .title("Preview")
        .borders(Borders::ALL)
        .border_style(if app.pane == Pane::Preview {
            selected
        } else {
            Style::default()
        });
    let preview_inner = right_block.inner(panes[preview_pane]);
    if !matches!(app.mode, Mode::Conflicts | Mode::Sync) {
        app.preview_inner = preview_inner;
    }
    let (right_title, right_text) = match app.mode {
        Mode::Conflicts => (
            "Conflict history",
            Text::from(
                app.conflicts
                    .iter()
                    .map(|conflict| {
                        let revisions = app
                            .conflict_history
                            .get(&conflict.note_id)
                            .into_iter()
                            .flatten()
                            .map(|(id, revision)| {
                                format!(
                                    "  {} {}{}",
                                    id,
                                    revision.materialized_path,
                                    if revision.deleted { " [deleted]" } else { "" }
                                )
                            })
                            .collect::<Vec<_>>()
                            .join("\n");
                        format!(
                            "{}\nwinner: {}\nconcurrent: {}\n{}",
                            conflict.note_id,
                            conflict.winning_revision,
                            conflict
                                .concurrent_revisions
                                .iter()
                                .map(ToString::to_string)
                                .collect::<Vec<_>>()
                                .join(", "),
                            revisions
                        )
                    })
                    .collect::<Vec<_>>()
                    .join("\n\n"),
            ),
        ),
        Mode::Sync => (
            "Synchronization (R retries)",
            Text::from(format!(
                "server\n{}\n\noperations\n{}\n\nmissing blobs\n{}\n\ndiagnostics\n{}",
                app.sync
                    .as_ref()
                    .map_or("offline", |status| match status.connectivity {
                        xo_core::sync_state::Connectivity::Connected => "connected",
                        xo_core::sync_state::Connectivity::Connecting => "connecting",
                        xo_core::sync_state::Connectivity::Offline => "offline",
                    }),
                app.operations
                    .iter()
                    .map(|value| format!(
                        "{} {} {:?} attempts={} {}",
                        value.id,
                        value.kind,
                        value.status,
                        value.attempts,
                        value.last_error.as_deref().unwrap_or("")
                    ))
                    .collect::<Vec<_>>()
                    .join("\n"),
                app.sync
                    .as_ref()
                    .map(|value| value.missing_blobs.join("\n"))
                    .unwrap_or_default(),
                app.diagnostics
                    .iter()
                    .map(|value| format!("{} [{}] {}", value.path, value.code, value.message))
                    .collect::<Vec<_>>()
                    .join("\n")
            )),
        ),
        _ => (
            "Preview",
            if app.selected_note().is_none() {
                Text::from("No notes match the current view and filter.")
            } else {
                let raw = app.decrypted_preview.as_ref().map_or_else(
                    || app.preview(None).unwrap_or_else(|error| format!("{error}")),
                    |value| value.as_str().to_owned(),
                );
                let markdown = app.prepare_preview_markdown(&raw, preview_inner.width);
                highlighted_markdown(&markdown)
            },
        ),
    };
    let right_block = right_block.title(right_title);
    let paragraph = Paragraph::new(right_text).wrap(Wrap { trim: false });
    let total_rows = visual_line_count(
        &app.preview_markdown
            .split('\n')
            .map(str::to_owned)
            .collect::<Vec<_>>(),
        preview_inner.width,
    );
    app.preview_viewport_height = usize::from(preview_inner.height.max(1));
    app.preview_max_scroll = total_rows
        .saturating_sub(app.preview_viewport_height)
        .min(usize::from(u16::MAX));
    app.preview_scroll = app.preview_scroll.min(app.preview_max_scroll);
    frame.render_widget(
        paragraph
            .scroll((u16::try_from(app.preview_scroll).unwrap_or(u16::MAX), 0))
            .block(right_block),
        panes[preview_pane],
    );
}

fn render_clients(frame: &mut Frame<'_>, app: &App, area: Rect) {
    let selected = Style::default()
        .fg(Color::Yellow)
        .add_modifier(Modifier::BOLD);
    let mut items = vec![ListItem::new(Line::styled(
        "  CLIENT ID",
        Style::default()
            .fg(Color::Cyan)
            .add_modifier(Modifier::BOLD),
    ))];
    if app.connected_clients.is_empty() {
        items.push(ListItem::new("  No clients are currently connected."));
    }
    for (index, client_id) in app.connected_clients.iter().enumerate() {
        let own = if client_id == &app.client_id {
            " (this TUI)"
        } else {
            ""
        };
        items.push(
            ListItem::new(format!(
                "{} {client_id}{own}",
                if index == app.selected { ">" } else { " " },
            ))
            .style(if index == app.selected {
                selected
            } else {
                Style::default()
            }),
        );
    }

    frame.render_widget(
        List::new(items).block(
            Block::default()
                .title("Connected clients")
                .borders(Borders::ALL)
                .border_style(Style::default().fg(Color::Cyan)),
        ),
        area,
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use xo_core::behavior::{
        ActionDescriptor, ActionEffect, ActionPlugin, Capability, Predicate, SubviewDescriptor,
        ViewDescriptor,
    };

    fn fixture() -> App {
        let mut behavior = WorkspaceBehavior {
            views: vec![ViewDescriptor {
                id: "notes".into(),
                name: "Notes".into(),
                key: Some("n".into()),
                show_tags: true,
                title_field: "title".into(),
                subtitle_field: None,
                sort_field: Some("title".into()),
                descending: false,
                preview: None,
                predicate: Predicate::Always,
                subviews: vec![],
            }],
            actions: vec![
                ActionDescriptor {
                    id: "done".into(),
                    description: "Mark done".into(),
                    predicate: Predicate::Always,
                    effects: vec![
                        ActionEffect::AddTag { tag: "done".into() },
                        ActionEffect::SetFieldNow {
                            field: "finished".into(),
                        },
                    ],
                    plugin: None,
                },
                ActionDescriptor {
                    id: "manage-tags".into(),
                    description: "Manage tags".into(),
                    predicate: Predicate::Always,
                    effects: vec![],
                    plugin: Some(ActionPlugin::TagPicker),
                },
            ],
            ..WorkspaceBehavior::default()
        };
        behavior
            .capability_grants
            .insert("done".into(), BTreeSet::from([Capability::MutateNote]));
        behavior.capability_grants.insert(
            "manage-tags".into(),
            BTreeSet::from([Capability::MutateNote]),
        );
        App::new(
            behavior,
            vec![Note {
                id: NoteId::new("note001"),
                frontmatter: Frontmatter::from([(
                    "title".into(),
                    FrontmatterValue::String("First".into()),
                )]),
                body: "Hello **world**".into(),
                path: "first.md".into(),
            }],
        )
    }

    #[test]
    fn preview_scroll_motions_clamp_to_the_rendered_content() {
        let mut app = fixture();
        app.preview_max_scroll = 8;
        app.scroll_preview_by(3);
        app.scroll_preview_by(-1);
        assert_eq!(app.preview_scroll, 2);
        app.scroll_preview_by(-20);
        assert_eq!(app.preview_scroll, 0);
        app.scroll_preview_to_bottom();
        assert_eq!(app.preview_scroll, 8);
        app.scroll_preview_by(1);
        assert_eq!(app.preview_scroll, 8);
    }

    #[test]
    fn selecting_another_note_resets_preview_scroll() {
        let mut app = fixture();
        app.notes.push(Note {
            id: NoteId::new("note002"),
            frontmatter: Frontmatter::from([(
                "title".into(),
                FrontmatterValue::String("Second".into()),
            )]),
            body: "Second note".into(),
            path: "second.md".into(),
        });
        app.prepare_preview_markdown("First note", 40);
        app.preview_scroll = 5;
        app.selected = 1;
        app.prepare_preview_markdown("Second note", 40);
        assert_eq!(app.preview_scroll, 0);
    }

    #[test]
    fn wrapped_line_count_accounts_for_word_boundaries() {
        let lines = vec!["123456 123456 123456".to_owned()];
        assert_eq!(visual_line_count(&lines, 10), 3);
        assert_eq!(visual_line_count(&[String::new()], 10), 1);
    }

    #[test]
    fn local_markdown_images_are_resolved_from_the_projection() {
        let projection = tempfile::tempdir().unwrap();
        let asset_dir = projection.path().join("assets");
        std::fs::create_dir_all(&asset_dir).unwrap();
        image::RgbImage::new(32, 24)
            .save(asset_dir.join("sample.png"))
            .unwrap();

        let mut app = fixture();
        app.projection_root = Some(projection.path().to_path_buf());
        app.kitty_graphics = true;
        let markdown = app.prepare_preview_markdown("![sample](assets/sample.png)", 32);
        assert!(markdown.contains("[Image: sample]"));
        assert_eq!(app.preview_images.len(), 1);
        assert!(!app.preview_images[0].base64_png.is_empty());
    }

    #[test]
    fn preview_image_paths_cannot_escape_the_projection() {
        let projection = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        image::RgbImage::new(8, 8)
            .save(outside.path().join("outside.png"))
            .unwrap();
        let mut app = fixture();
        app.projection_root = Some(projection.path().to_path_buf());
        app.kitty_graphics = true;
        let markdown = app.prepare_preview_markdown("![outside](../outside.png)", 32);
        assert_eq!(markdown, "![outside](../outside.png)");
        assert!(app.preview_images.is_empty());
    }

    #[test]
    fn kitty_images_are_sent_in_chunked_graphics_sequences() {
        let image = PreviewImage {
            start_row: 0,
            id: 123,
            columns: 20,
            rows: 4,
            pixel_width: 200,
            pixel_height: 80,
            base64_png: "A".repeat(5000),
        };
        let mut output = Vec::new();
        write_kitty_png(&mut output, &image).unwrap();
        write_kitty_placement(&mut output, &image, 0, image.pixel_height, image.rows).unwrap();
        let output = String::from_utf8(output).unwrap();
        assert!(output.starts_with("\x1b_Ga=t,f=100,t=d,i=123,q=2,m=1;"));
        assert!(output.contains("\x1b_Gm=0;"));
        assert!(output.contains("\x1b_Ga=p,i=123,p=123,x=0,y=0,w=200,h=80,c=20,r=4,C=1,q=2;"));
        assert!(output.ends_with("\x1b\\"));
    }

    #[test]
    fn kitty_images_are_cached_and_hidden_placements_are_removed() {
        let mut app = fixture();
        app.kitty_graphics = true;
        app.preview_inner = Rect::new(4, 2, 24, 8);
        app.preview_scroll = 2;
        app.preview_images.push(PreviewImage {
            start_row: 1,
            id: 321,
            columns: 20,
            rows: 4,
            pixel_width: 200,
            pixel_height: 80,
            base64_png: "QUJD".into(),
        });

        let mut first_frame = Vec::new();
        app.render_kitty_images(&mut first_frame).unwrap();
        let first_frame = String::from_utf8(first_frame).unwrap();
        assert!(first_frame.contains("a=t,f=100"));
        assert!(first_frame.contains("a=p,i=321,p=321"));
        assert!(first_frame.contains("y=20,w=200,h=60,c=20,r=3"));

        let mut second_frame = Vec::new();
        app.render_kitty_images(&mut second_frame).unwrap();
        let second_frame = String::from_utf8(second_frame).unwrap();
        assert!(!second_frame.contains("a=t,f=100"));
        assert!(second_frame.contains("a=p,i=321,p=321"));

        app.preview_inner.height = 0;
        let mut hidden_frame = Vec::new();
        app.render_kitty_images(&mut hidden_frame).unwrap();
        let hidden_frame = String::from_utf8(hidden_frame).unwrap();
        assert!(hidden_frame.contains("a=d,d=p,i=321,p=321"));
        assert!(!hidden_frame.contains("a=p,i=321,p=321"));
    }

    #[test]
    fn multi_selection_tag_picker_updates_every_selected_note() {
        let mut app = fixture();
        app.notes.push(Note {
            id: NoteId::new("note002"),
            frontmatter: Frontmatter::from([
                ("title".into(), FrontmatterValue::String("Second".into())),
                (
                    "tags".into(),
                    FrontmatterValue::Sequence(vec![FrontmatterValue::String("old".into())]),
                ),
            ]),
            body: "Second body".into(),
            path: "second.md".into(),
        });
        app.selected = 0;
        app.toggle_selected_note();
        app.selected = 1;
        app.toggle_selected_note();
        app.tag_picker_tags = BTreeSet::from(["managed".into(), "shared".into()]);
        let changed = app.apply_tag_picker();
        assert_eq!(changed.len(), 2);
        for note in changed {
            assert_eq!(note_tags(&note), vec!["managed", "shared"]);
        }
    }

    #[test]
    fn shell_renders_navigation_preview_search_and_action_picker() {
        let mut app = fixture();
        app.search = "fir".into();
        app.action_query = "dn".into();
        assert_eq!(app.matching_actions()[0].id, "done");
        app.action_query = "manage".into();
        assert!(app.matching_tui_actions().contains(&"manage-tags".into()));
        let changed = app.run_action("done").unwrap();
        let finished = match changed.frontmatter.get("finished") {
            Some(FrontmatterValue::String(value)) => value,
            value => panic!("expected finished timestamp, got {value:?}"),
        };
        time::OffsetDateTime::parse(finished, &time::format_description::well_known::Rfc3339)
            .unwrap();
        let mut terminal = Terminal::new(TestBackend::new(100, 20)).unwrap();
        terminal.draw(|frame| render(frame, &mut app)).unwrap();
        let screen = terminal
            .backend()
            .buffer()
            .content
            .iter()
            .map(ratatui::buffer::Cell::symbol)
            .collect::<String>();
        assert!(screen.contains("Tags"));
        assert!(screen.contains("First"));
        assert!(screen.contains("Hello **world**"));
        assert!(screen.contains(&format!("xo {}", xo_core::version::VERSION)));
        assert!(screen.contains("Preview"));
        assert!(screen.contains("[:] actions"));
        assert!(screen.contains("[/] search"));
        assert!(screen.contains("[e] edit"));
        assert!(
            terminal.backend().buffer().content[1_900..]
                .iter()
                .filter(|cell| !cell.symbol().trim().is_empty())
                .all(|cell| cell.fg == Color::White)
        );
        assert!(!screen.contains("Offline"));
        assert!(!screen.contains("↑↓/jk"));
    }

    #[test]
    fn selection_boxes_are_hidden_without_selection() {
        let mut app = fixture();
        let mut terminal = Terminal::new(TestBackend::new(80, 20)).unwrap();
        terminal.draw(|frame| render(frame, &mut app)).unwrap();
        let screen = terminal
            .backend()
            .buffer()
            .content
            .iter()
            .map(ratatui::buffer::Cell::symbol)
            .collect::<String>();
        assert!(!screen.contains("[ ]"));
        app.toggle_selected_note();
        terminal.draw(|frame| render(frame, &mut app)).unwrap();
        let screen = terminal
            .backend()
            .buffer()
            .content
            .iter()
            .map(ratatui::buffer::Cell::symbol)
            .collect::<String>();
        assert!(screen.contains("[x]"));
    }

    #[test]
    fn clear_search_resets_filter_selection_and_mode() {
        let mut app = fixture();
        app.search = "missing".into();
        app.selected = 4;
        app.mode = Mode::Search;
        app.clear_search();
        assert!(app.search.is_empty());
        assert_eq!(app.selected, 0);
        assert_eq!(app.mode, Mode::Normal);
    }

    #[test]
    fn plugin_failure_notice_remains_visible_after_returning_to_the_workspace() {
        let mut app = fixture();
        app.message = "Notice: plugin action failed: token unavailable".into();
        let mut terminal = Terminal::new(TestBackend::new(100, 20)).unwrap();
        terminal.draw(|frame| render(frame, &mut app)).unwrap();
        let screen = terminal
            .backend()
            .buffer()
            .content
            .iter()
            .map(ratatui::buffer::Cell::symbol)
            .collect::<String>();
        assert!(screen.contains("Notice: plugin action failed"));
    }

    #[test]
    fn global_steel_plugin_action_is_available_with_or_without_a_selected_note() {
        let mut app = fixture();
        app.behavior.actions.push(ActionDescriptor {
            id: "catalog-search".into(),
            description: "Search a catalog".into(),
            predicate: Predicate::Always,
            effects: vec![],
            plugin: Some(ActionPlugin::Steel {
                path: "plugins/catalog.scm".into(),
                entrypoint: "xo-plugin-run".into(),
                prompt: "Search terms".into(),
                capabilities: BTreeSet::from([
                    Capability::CreateNote,
                    Capability::Network,
                    Capability::ReadSecret,
                ]),
            }),
        });
        app.action_query = "catalog".into();
        assert_eq!(app.matching_actions()[0].id, "catalog-search");

        app.search = "no selected note".into();
        assert!(app.selected_note().is_none());
        assert_eq!(app.matching_actions()[0].id, "catalog-search");
    }

    #[test]
    fn clients_mode_replaces_the_note_workspace_with_a_full_screen_list() {
        let mut app = fixture();
        app.connected_clients = vec!["test-client".to_owned(), "browser".to_owned()];
        app.client_id = "test-client".to_owned();
        app.mode = Mode::Clients;
        let mut terminal = Terminal::new(TestBackend::new(100, 20)).unwrap();
        terminal.draw(|frame| render(frame, &mut app)).unwrap();
        let screen = terminal
            .backend()
            .buffer()
            .content
            .iter()
            .map(ratatui::buffer::Cell::symbol)
            .collect::<String>();
        assert!(screen.contains("Connected clients"));
        assert!(screen.contains("CLIENT ID"));
        assert!(screen.contains("test-client (this TUI)"));
        assert!(screen.contains("browser"));
        assert!(screen.contains("[down/k] select"));
        assert!(!screen.contains("First"));
        assert!(!screen.contains("Preview"));
        assert!(!screen.contains("Tags ·"));
        assert!(!screen.contains("Notes ·"));
    }

    #[test]
    fn action_picker_lists_callable_actions_and_footer_uses_custom_keys() {
        let mut app = fixture();
        app.keymap = KeyMap::from_source(
            r#"(keys (bind ";" action_picker) (bind "v" open_view_picker) (bind "/" open_search) (bind "e" edit_item) (bind "n" create_item) (bind "d" delete_item) (bind "q" quit))"#,
        )
        .unwrap();
        app.mode = Mode::ActionPicker;
        assert!(
            app.matching_tui_actions()
                .contains(&"open_sync_status".to_owned())
        );
        app.action_query = "peer".into();
        assert!(
            app.matching_tui_actions()
                .contains(&"open_peers".to_owned())
        );
        app.action_query = "edit_".into();
        let mut terminal = Terminal::new(TestBackend::new(100, 20)).unwrap();
        terminal.draw(|frame| render(frame, &mut app)).unwrap();
        let screen = terminal
            .backend()
            .buffer()
            .content
            .iter()
            .map(ratatui::buffer::Cell::symbol)
            .collect::<String>();
        assert!(screen.contains("[;] actions"));
        assert!(screen.contains("edit_workspace_config"), "{screen}");
        app.action_query = "open".into();
        app.action_index = 1;
        assert_eq!(
            app.selected_tui_action(),
            app.matching_tui_actions().get(1).cloned()
        );
        assert_ne!(app.selected_tui_action().as_deref(), Some("open"));
    }

    #[test]
    fn reverse_sort_keeps_index_items_above_ordinary_notes() {
        let mut app = fixture();
        app.notes[0]
            .frontmatter
            .insert("index".into(), FrontmatterValue::Bool(true));
        let mut ordinary = app.notes[0].clone();
        ordinary.id = NoteId::new("note002");
        ordinary.frontmatter.insert(
            "title".into(),
            FrontmatterValue::String("Later ordinary".into()),
        );
        ordinary.frontmatter.remove("index");
        app.notes.push(ordinary);
        app.toggle_sort();
        assert!(matches!(
            app.visible_notes()[0].frontmatter.get("index"),
            Some(FrontmatterValue::Bool(true))
        ));
    }

    #[test]
    fn note_list_groups_the_configured_sort_field_by_year() {
        let mut app = fixture();
        app.set_view("notes");
        app.behavior.views[0].sort_field = Some("published".into());
        app.notes[0].frontmatter.insert(
            "published".into(),
            FrontmatterValue::String("2024-03-01".into()),
        );
        let mut newer = app.notes[0].clone();
        newer.id = NoteId::new("note002");
        newer.frontmatter.insert(
            "published".into(),
            FrontmatterValue::String("2025-04-01".into()),
        );
        app.notes.push(newer.clone());
        newer.id = NoteId::new("note003");
        app.notes.push(newer);
        let mut terminal = Terminal::new(TestBackend::new(100, 20)).unwrap();
        terminal.draw(|frame| render(frame, &mut app)).unwrap();
        let screen = terminal
            .backend()
            .buffer()
            .content
            .iter()
            .map(ratatui::buffer::Cell::symbol)
            .collect::<String>();
        assert!(screen.contains("2024 (1)"), "{screen}");
        assert!(screen.contains("2025 (2)"), "{screen}");
    }

    #[test]
    fn filter_keeps_selection_valid_and_goto_selects_a_view_by_unique_prefix() {
        let mut app = fixture();
        app.selected = 42;
        assert_eq!(app.selected_note().unwrap().id.as_str(), "note001");
        app.search = "missing".into();
        assert!(app.selected_note().is_none());
        app.search.clear();
        app.behavior.views.extend([
            ViewDescriptor {
                id: "news".into(),
                name: "News".into(),
                key: None,
                show_tags: false,
                title_field: "title".into(),
                subtitle_field: None,
                sort_field: None,
                descending: false,
                preview: None,
                predicate: Predicate::Always,
                subviews: vec![],
            },
            ViewDescriptor {
                id: "books".into(),
                name: "Books".into(),
                key: None,
                show_tags: true,
                title_field: "title".into(),
                subtitle_field: None,
                sort_field: None,
                descending: false,
                preview: None,
                predicate: Predicate::Always,
                subviews: vec![SubviewDescriptor {
                    id: "reading".into(),
                    name: "Reading".into(),
                    sort_field: None,
                    predicate: Predicate::Always,
                }],
            },
        ]);
        let choices = app.goto_choices();
        assert_eq!(
            choices
                .iter()
                .map(|choice| (choice.label.as_str(), choice.prefix.as_str()))
                .collect::<Vec<_>>(),
            vec![
                ("Notes", "no"),
                ("News", "ne"),
                ("Books", "b"),
                ("Books / Reading", "r"),
            ]
        );
        let main_choices = app.main_view_choices();
        assert_eq!(
            main_choices
                .iter()
                .map(|choice| (choice.label.as_str(), choice.navigation_key.as_str()))
                .collect::<Vec<_>>(),
            vec![("Notes", "n"), ("News", "e"), ("Books", "b")]
        );
        assert!(app.choose_main_view_key('b'));
        assert_eq!(app.active_view, "books");
        assert_eq!(app.active_subview.as_deref(), Some("reading"));
        assert_eq!(app.subview_header(), "[Reading]");
        assert!(app.goto_view_path("books/reading"));
        assert_eq!(app.active_view, "books");
        assert_eq!(app.active_subview.as_deref(), Some("reading"));

        app.goto_input = "ne".into();
        assert!(app.goto_is_unambiguous());
        assert!(app.choose_goto());
        assert_eq!(app.active_view, "news");
        assert!(!app.tags_visible);
    }

    #[test]
    fn required_creation_fields_and_default_preview_are_present() {
        let frontmatter = required_frontmatter(
            Frontmatter::from([("title".into(), FrontmatterValue::String("Kept".into()))]),
            "note001",
            "2026-07-22T10:00:00+00:00",
        );
        for field in ["id", "created", "tags", "title", "type"] {
            assert!(frontmatter.contains_key(field));
        }
        let mut app = fixture();
        app.notes[0].frontmatter = frontmatter;
        let preview = app.preview(None).unwrap();
        assert!(preview.starts_with("---\n"));
        assert!(preview.contains("title: Kept"));
        assert!(preview.contains("type: note"));
        assert!(preview.contains("created: 2026-07-22T10:00:00+00:00"));
        assert!(preview.contains("Hello **world**"));
    }

    #[test]
    fn search_and_goto_menu_render_between_header_and_content() {
        let mut app = fixture();
        app.mode = Mode::Search;
        app.search = "first".into();
        let mut terminal = Terminal::new(TestBackend::new(120, 24)).unwrap();
        terminal.draw(|frame| render(frame, &mut app)).unwrap();
        let search_screen = terminal
            .backend()
            .buffer()
            .content
            .iter()
            .map(ratatui::buffer::Cell::symbol)
            .collect::<String>();
        assert!(search_screen.contains("Filter notes"));
        assert!(search_screen.contains("/first"));

        app.mode = Mode::Goto;
        terminal.draw(|frame| render(frame, &mut app)).unwrap();
        let view_screen = terminal
            .backend()
            .buffer()
            .content
            .iter()
            .map(ratatui::buffer::Cell::symbol)
            .collect::<String>();
        assert!(view_screen.contains("Goto view"));
        assert!(view_screen.contains("→ [n] Notes"));

        app.mode = Mode::CreateTitle;
        app.create_title = "A new thought".into();
        terminal.draw(|frame| render(frame, &mut app)).unwrap();
        let create_screen = terminal
            .backend()
            .buffer()
            .content
            .iter()
            .map(ratatui::buffer::Cell::symbol)
            .collect::<String>();
        assert!(create_screen.contains("New item title"));
        assert!(create_screen.contains("Title: A new thought"));

        app.mode = Mode::CreateEncryptedTitle;
        terminal.draw(|frame| render(frame, &mut app)).unwrap();
        let encrypted_screen = terminal
            .backend()
            .buffer()
            .content
            .iter()
            .map(ratatui::buffer::Cell::symbol)
            .collect::<String>();
        assert!(encrypted_screen.contains("New encrypted item title"));
    }

    #[test]
    fn raw_markdown_highlighting_preserves_text_and_marks_syntax() {
        let raw = "---\ntitle: Example\n---\n# Heading\n[link](target)\n";
        let highlighted = highlighted_markdown(raw);
        assert_eq!(highlighted.lines[0].spans[0].style.fg, Some(Color::Magenta));
        assert_eq!(highlighted.lines[1].spans[0].style.fg, Some(Color::Cyan));
        assert_eq!(highlighted.lines[3].spans[0].style.fg, Some(Color::Green));
        assert_eq!(highlighted.lines[4].spans[0].style.fg, Some(Color::Cyan));
        assert_eq!(
            highlighted
                .lines
                .iter()
                .map(|line| {
                    line.spans
                        .iter()
                        .map(|span| span.content.as_ref())
                        .collect::<String>()
                })
                .collect::<Vec<_>>()
                .join("\n"),
            raw
        );
    }

    #[test]
    fn delete_and_restore_retain_note() {
        let mut app = fixture();
        let note = app.delete_selected().unwrap();
        assert!(app.notes.is_empty());
        app.restore(&note.id).unwrap();
        assert_eq!(app.notes.len(), 1);
    }

    #[test]
    fn encrypted_preview_and_temp_edit_require_the_passphrase() {
        let mut app = fixture();
        app.notes[0].frontmatter.insert(
            "created".into(),
            FrontmatterValue::String("2026-01-02T03:04:05+00:00".into()),
        );
        app.notes[0].body = encryption::encrypt("note001", "correct", "secret").unwrap();
        assert!(app.preview(None).is_err());
        assert!(app.unlock_preview("wrong").is_err());
        app.unlock_preview("correct").unwrap();
        assert!(
            app.decrypted_preview
                .as_deref()
                .is_some_and(|preview| preview.contains("secret"))
        );
        let args = [
            OsStr::new("-c"),
            OsStr::new(
                "printf '%s' '---\nid: replaced\ntitle: Changed encrypted title\ntype: note\ntags: []\n---\nchanged' > \"$1\"",
            ),
            OsStr::new("_"),
        ];
        let note = app
            .edit_encrypted_with("correct", OsStr::new("sh"), &args)
            .unwrap();
        assert!(app.decrypted_preview.is_none());
        assert_eq!(
            encryption::decrypt("note001", "correct", &note.body).unwrap(),
            "changed"
        );
        assert_eq!(note.id.as_str(), "note001");
        assert_eq!(
            note.frontmatter.get("id"),
            Some(&FrontmatterValue::String("note001".into()))
        );
        assert_eq!(
            note.frontmatter.get("title"),
            Some(&FrontmatterValue::String("Changed encrypted title".into()))
        );
    }

    #[test]
    fn external_editor_may_atomically_replace_the_temporary_file() {
        let args = [
            OsStr::new("-c"),
            OsStr::new(
                "case \"$1\" in *.xo.md) ;; *) exit 9;; esac; \
                 printf changed > \"$1.next\"; mv \"$1.next\" \"$1\"",
            ),
            OsStr::new("_"),
        ];
        let edited = external_edit_with(OsStr::new("sh"), &args, b"initial").unwrap();
        assert_eq!(edited, b"changed");

        let config_args = [
            OsStr::new("-c"),
            OsStr::new("case \"$1\" in *.xo.scm) ;; *) exit 9;; esac; printf config > \"$1\""),
            OsStr::new("_"),
        ];
        let edited =
            external_edit_with_suffix(OsStr::new("sh"), &config_args, b"initial", ".xo.scm")
                .unwrap();
        assert_eq!(edited, b"config");
    }

    #[test]
    fn multi_tag_filter_is_conjunctive() {
        let mut app = fixture();
        app.notes.push(Note {
            id: NoteId::new("note002"),
            frontmatter: Frontmatter::from([
                ("title".into(), FrontmatterValue::String("Second".into())),
                (
                    "tags".into(),
                    FrontmatterValue::Sequence(vec![
                        FrontmatterValue::String("a".into()),
                        FrontmatterValue::String("b".into()),
                    ]),
                ),
            ]),
            body: String::new(),
            path: "second.md".into(),
        });
        app.toggle_tag("a");
        app.toggle_tag("b");
        assert_eq!(app.visible_notes().len(), 1);
        assert_eq!(app.visible_notes()[0].id.as_str(), "note002");
    }

    #[test]
    fn tag_pane_lists_counts_and_toggles_the_highlighted_filter() {
        let mut app = fixture();
        app.notes[0].frontmatter.insert(
            "tags".into(),
            FrontmatterValue::Sequence(vec![FrontmatterValue::String("rust".into())]),
        );
        assert_eq!(app.available_tags(), vec![("rust".into(), 1)]);
        app.pane = Pane::Tags;
        // Space's default toggle_selection action reaches this method. In the
        // tag pane it must toggle the tag rather than start note selection.
        app.toggle_selected_note();
        assert!(app.selected_tags.contains("rust"));
        assert!(app.selected_notes.is_empty());

        let mut terminal = Terminal::new(TestBackend::new(100, 20)).unwrap();
        terminal.draw(|frame| render(frame, &mut app)).unwrap();
        let screen = terminal
            .backend()
            .buffer()
            .content
            .iter()
            .map(ratatui::buffer::Cell::symbol)
            .collect::<String>();
        assert!(screen.contains("[x] rust (1)"));

        app.toggle_tags_visible();
        assert_eq!(app.pane, Pane::Notes);
        terminal.draw(|frame| render(frame, &mut app)).unwrap();
        let screen = terminal
            .backend()
            .buffer()
            .content
            .iter()
            .map(ratatui::buffer::Cell::symbol)
            .collect::<String>();
        assert!(!screen.contains("Tags · 1 selected"));
    }

    #[test]
    fn horizontal_focus_moves_spatially_across_visible_panes() {
        let mut app = fixture();
        app.pane = Pane::Tags;

        app.focus_left();
        assert_eq!(app.pane, Pane::Tags);
        app.focus_right();
        assert_eq!(app.pane, Pane::Notes);
        app.focus_right();
        assert_eq!(app.pane, Pane::Preview);
        app.focus_right();
        assert_eq!(app.pane, Pane::Preview);
        app.focus_left();
        assert_eq!(app.pane, Pane::Notes);
        app.focus_left();
        assert_eq!(app.pane, Pane::Tags);

        app.toggle_tags_visible();
        assert_eq!(app.pane, Pane::Notes);
        app.focus_left();
        assert_eq!(app.pane, Pane::Notes);
        app.focus_right();
        assert_eq!(app.pane, Pane::Preview);
        app.focus_left();
        assert_eq!(app.pane, Pane::Notes);
    }

    #[test]
    fn tag_counts_are_faceted_by_view_search_and_selected_tags() {
        let mut app = fixture();
        app.behavior.views[0].predicate = Predicate::FieldEquals {
            field: "type".into(),
            value: "note".into(),
        };
        app.set_view("notes");
        app.notes = vec![
            tagged_note("note001", "Alpha", "note", &["rust", "work"]),
            tagged_note("note002", "Beta", "note", &["rust", "personal"]),
            tagged_note(
                "note003",
                "Alpha document",
                "document",
                &["rust", "personal"],
            ),
            tagged_note("note004", "Gamma", "note", &["work"]),
        ];

        assert_eq!(
            app.available_tags(),
            vec![
                ("personal".into(), 1),
                ("rust".into(), 2),
                ("work".into(), 2),
            ]
        );
        app.toggle_tag("rust");
        assert_eq!(
            app.available_tags(),
            vec![
                ("personal".into(), 1),
                ("rust".into(), 2),
                ("work".into(), 1),
            ]
        );
        app.search = "Alpha".into();
        assert_eq!(
            app.available_tags(),
            vec![("rust".into(), 1), ("work".into(), 1)]
        );
    }

    fn tagged_note(id: &str, title: &str, item_type: &str, tags: &[&str]) -> Note {
        Note {
            id: NoteId::new(id),
            frontmatter: Frontmatter::from([
                ("title".into(), FrontmatterValue::String(title.into())),
                ("type".into(), FrontmatterValue::String(item_type.into())),
                (
                    "tags".into(),
                    FrontmatterValue::Sequence(
                        tags.iter()
                            .map(|tag| FrontmatterValue::String((*tag).into()))
                            .collect(),
                    ),
                ),
            ]),
            body: String::new(),
            path: format!("{id}.md"),
        }
    }
}
