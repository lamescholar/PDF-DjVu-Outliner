mod outline;

use gtk4::gdk::{Display, Key, ModifierType};
use gtk4::{
    gio, glib, prelude::*, Application, ApplicationWindow, Box as GtkBox, Button, ComboBoxText,
    CssProvider, Entry, EventControllerKey, FileChooserAction, FileChooserDialog, Grid, Label,
    Orientation, PropagationPhase, ResponseType, ScrolledWindow, SpinButton, TextView, WrapMode,
    STYLE_PROVIDER_PRIORITY_APPLICATION,
};
use outline::{
    apply_formatted_bookmarks, extract_tabulated_bookmarks, generate_outline_preview,
    DocumentFormat,
};
use std::cell::RefCell;
use std::fs;
use std::path::{Path, PathBuf};
use std::rc::Rc;

const DEFAULT_BASE_LEVEL: usize = 0;

#[derive(Clone, Debug)]
struct AppSettings {
    font_family: String,
    font_size_pt: u32,
}

impl Default for AppSettings {
    fn default() -> Self {
        Self {
            font_family: "Liberation Mono".to_string(),
            font_size_pt: 13,
        }
    }
}

fn settings_path() -> PathBuf {
    let mut dir = gtk4::glib::user_config_dir();
    dir.push("pdf-djvu-outliner");
    dir.push("settings.conf");
    dir
}

fn load_settings() -> AppSettings {
    let path = settings_path();
    let Ok(content) = fs::read_to_string(path) else {
        return AppSettings::default();
    };

    let mut settings = AppSettings::default();
    for line in content.lines() {
        if let Some((key, val)) = line.split_once('=') {
            match key.trim() {
                "font_family" if !val.trim().is_empty() => {
                    settings.font_family = val.trim().to_string();
                }
                "font_size_pt" => {
                    if let Ok(size) = val.trim().parse::<u32>() {
                        settings.font_size_pt = size.clamp(7, 48);
                    }
                }
                _ => {}
            }
        }
    }
    settings
}

fn save_settings(settings: &AppSettings) {
    let path = settings_path();
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let content = format!(
        "font_family={}\nfont_size_pt={}\n",
        settings.font_family, settings.font_size_pt
    );
    let _ = fs::write(path, content);
}

fn build_font_css(font_family: &str, font_size_pt: u32) -> String {
    let escaped_family = font_family.replace('\\', "\\\\").replace('"', "\\\"");
    format!(
        "
- {{
            font-size: 11pt;
        }}
        textview.outline-editor,
        textview.outline-editor text {{
            font-family: \"{escaped_family}\", monospace;
            font-size: {font_size_pt}pt;
            padding: 8px 10px;
        }}
        "
    )
}

fn apply_font_css(provider: &CssProvider, settings: &AppSettings) {
    provider.load_from_data(&build_font_css(&settings.font_family, settings.font_size_pt));
}

fn trailing_page_span(line: &str) -> Option<(usize, usize)> {
    let trimmed_end = line.trim_end();
    let start = trimmed_end
        .char_indices()
        .rev()
        .take_while(|(_, ch)| ch.is_ascii_digit())
        .last()?
        .0;

    if start > 0
        && trimmed_end[..start]
            .chars()
            .next_back()?
            .is_ascii_alphanumeric()
    {
        return None;
    }

    trimmed_end[start..].parse::<i64>().ok()?;
    Some((start, trimmed_end.len()))
}

fn shift_line_page_number(line: &str, delta: i64) -> Option<String> {
    let (start, end) = trailing_page_span(line)?;
    let page = line[start..end].parse::<i64>().ok()?;
    let shifted = page.saturating_add(delta).max(1);
    Some(format!("{}{shifted}{}", &line[..start], &line[end..]))
}

fn shift_outline_pages(
    text: &str,
    start_line: usize,
    end_line_inclusive: usize,
    delta: i64,
) -> (String, usize) {
    let has_trailing_newline = text.ends_with('\n');
    let mut lines: Vec<String> = text.lines().map(|l| l.to_string()).collect();
    if lines.is_empty() {
        return (text.to_string(), 0);
    }

    let clamped_start = start_line.min(lines.len().saturating_sub(1));
    let clamped_end = end_line_inclusive.min(lines.len().saturating_sub(1));
    if clamped_start > clamped_end {
        return (text.to_string(), 0);
    }

    let mut changed_count = 0;
    for line in &mut lines[clamped_start..=clamped_end] {
        if let Some(shifted) = shift_line_page_number(line, delta) {
            *line = shifted;
            changed_count += 1;
        }
    }

    let mut result = lines.join("\n");
    if has_trailing_newline {
        result.push('\n');
    }
    (result, changed_count)
}

fn shift_lines_tab(
    text: &str,
    start_line: usize,
    end_line_inclusive: usize,
    indent_right: bool,
) -> String {
    let has_trailing_newline = text.ends_with('\n');
    let mut lines: Vec<String> = text.lines().map(|l| l.to_string()).collect();
    if lines.is_empty() {
        return text.to_string();
    }

    let clamped_start = start_line.min(lines.len().saturating_sub(1));
    let clamped_end = end_line_inclusive.min(lines.len().saturating_sub(1));
    if clamped_start > clamped_end {
        return text.to_string();
    }

    for line in &mut lines[clamped_start..=clamped_end] {
        if indent_right {
            line.insert(0, '\t');
        } else if let Some(stripped) = line.strip_prefix('\t') {
            *line = stripped.to_string();
        }
    }

    let mut result = lines.join("\n");
    if has_trailing_newline {
        result.push('\n');
    }
    result
}

fn join_lines(text: &str, line_idx: usize) -> (String, bool) {
    let has_trailing_newline = text.ends_with('\n');
    let mut lines: Vec<String> = text.lines().map(|l| l.to_string()).collect();
    if lines.len() < 2 || line_idx == 0 || line_idx >= lines.len() {
        return (text.to_string(), false);
    }

    // Do nothing if the cursor is on a line ending with a page number.
    if trailing_page_span(&lines[line_idx]).is_some() {
        return (text.to_string(), false);
    }

    let part = lines[line_idx].trim();
    if part.is_empty() {
        return (text.to_string(), false);
    }

    let prev = &lines[line_idx - 1];
    let merged = if let Some((p_start, p_end)) = trailing_page_span(prev) {
        let head = prev[..p_start].trim_end();
        let sep = if head.is_empty() { "" } else { " " };
        format!("{head}{sep}{part} {}{}", &prev[p_start..p_end], &prev[p_end..])
    } else {
        let head = prev.trim_end();
        let sep = if head.is_empty() { "" } else { " " };
        format!("{head}{sep}{part}")
    };

    lines[line_idx - 1] = merged;
    lines.remove(line_idx);

    let mut result = lines.join("\n");
    if has_trailing_newline {
        result.push('\n');
    }
    (result, true)
}

fn suggested_filename(output_text: &str, input_text: &str, fmt: DocumentFormat) -> String {
    for candidate in [output_text.trim(), input_text.trim()] {
        if !candidate.is_empty() {
            if let Some(name) = Path::new(candidate).file_name().and_then(|n| n.to_str()) {
                if !name.is_empty() {
                    return name.to_string();
                }
            }
        }
    }
    match fmt {
        DocumentFormat::Pdf => "out.pdf".to_string(),
        DocumentFormat::Djvu => "out.djvu".to_string(),
    }
}

fn initial_save_folder(output_text: &str, input_text: &str) -> Option<PathBuf> {
    for candidate in [output_text.trim(), input_text.trim()] {
        if candidate.is_empty() {
            continue;
        }
        let path = Path::new(candidate);
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                return Some(parent.to_path_buf());
            }
        }
    }
    None
}

fn pick_file(
    parent: &ApplicationWindow,
    title: &str,
    action: FileChooserAction,
    initial_folder: Option<&Path>,
    suggested_name: Option<&str>,
    on_selected: impl Fn(PathBuf) + 'static,
) {
    let dialog = FileChooserDialog::new(
        Some(title),
        Some(parent),
        action,
        &[("Cancel", ResponseType::Cancel), ("Select", ResponseType::Accept)],
    );

    if let Some(folder) = initial_folder {
        let gfile = gio::File::for_path(folder);
        let _ = dialog.set_current_folder(Some(&gfile));
    }

    if action == FileChooserAction::Save {
        if let Some(name) = suggested_name {
            dialog.set_current_name(name);
        }
    }

    dialog.connect_response(move |dlg, response| {
        if response == ResponseType::Accept {
            if let Some(file) = dlg.file() {
                if let Some(path) = file.path() {
                    on_selected(path);
                }
            }
        }
        dlg.close();
    });

    dialog.show();
}

fn main() {
    let app = Application::builder()
        .application_id("org.example.PdfDjvuOutliner")
        .build();

    app.connect_activate(|app| {
        let initial_settings = load_settings();
        let settings_state = Rc::new(RefCell::new(initial_settings.clone()));

        let css_provider = Rc::new(RefCell::new(CssProvider::new()));
        apply_font_css(&css_provider.borrow(), &initial_settings);

        if let Some(display) = Display::default() {
            gtk4::style_context_add_provider_for_display(
                &display,
                &*css_provider.borrow(),
                STYLE_PROVIDER_PRIORITY_APPLICATION,
            );
        }

        let window = ApplicationWindow::builder()
            .application(app)
            .title("PDF & DjVu Outliner")
            .default_width(840)
            .default_height(680)
            .build();

        window.maximize();

        let main_box = GtkBox::new(Orientation::Vertical, 10);
        main_box.set_margin_top(14);
        main_box.set_margin_bottom(14);
        main_box.set_margin_start(14);
        main_box.set_margin_end(14);

        let grid = Grid::new();
        grid.set_row_spacing(8);
        grid.set_column_spacing(10);

        // Format selector
        let format_combo = ComboBoxText::new();
        format_combo.append(Some("pdf"), "PDF (cpdf)");
        format_combo.append(Some("djvu"), "DjVu (djvused)");
        format_combo.set_active_id(Some("pdf"));

        // Input document row
        let input_entry = Entry::new();
        input_entry.set_hexpand(true);
        let input_btn = Button::with_label("Browse Input...");

        // Output document row
        let output_entry = Entry::new();
        output_entry.set_hexpand(true);
        let output_btn = Button::with_label("Save As...");

        // Top numeric & shift controls
        let offset_spin = SpinButton::with_range(-10000.0, 10000.0, 1.0);
        offset_spin.set_value(0.0);
        let apply_offset_btn = Button::with_label("Apply Offset");
        let shift_down_btn = Button::with_label("Shift Down");
        let shift_up_btn = Button::with_label("Shift Up");
        let shift_left_btn = Button::with_label("Shift Left");
        let shift_right_btn = Button::with_label("Shift Right");

        let open_level_spin = SpinButton::with_range(0.0, 20.0, 1.0);
        open_level_spin.set_value(1.0);

        // Compact editor font controls (placed at bottom right)
        let font_combo = ComboBoxText::builder()
            .has_entry(true)
            .hexpand(false)
            .build();
        for preset in ["Monospace", "DejaVu Sans Mono", "Liberation Mono"] {
            font_combo.append_text(preset);
        }
        if let Some(entry) = font_combo.child().and_downcast::<Entry>() {
            entry.set_text(&initial_settings.font_family);
            entry.set_width_chars(12);
            entry.set_max_width_chars(14);
            entry.set_hexpand(false);
        }

        let font_size_spin = SpinButton::with_range(7.0, 48.0, 1.0);
        font_size_spin.set_value(initial_settings.font_size_pt as f64);

        grid.attach(&Label::new(Some("Format:")), 0, 0, 1, 1);
        grid.attach(&format_combo, 1, 0, 2, 1);

        grid.attach(&Label::new(Some("Input File:")), 0, 1, 1, 1);
        grid.attach(&input_entry, 1, 1, 1, 1);
        grid.attach(&input_btn, 2, 1, 1, 1);

        grid.attach(&Label::new(Some("Output File:")), 0, 2, 1, 1);
        grid.attach(&output_entry, 1, 2, 1, 1);
        grid.attach(&output_btn, 2, 2, 1, 1);

        let opts_box = GtkBox::new(Orientation::Horizontal, 10);
        opts_box.append(&Label::new(Some("Page Offset:")));
        opts_box.append(&offset_spin);
        opts_box.append(&apply_offset_btn);
        opts_box.append(&shift_down_btn);
        opts_box.append(&shift_up_btn);
        opts_box.append(&shift_left_btn);
        opts_box.append(&shift_right_btn);
        opts_box.append(&Label::new(Some("Open To Level (PDF):")));
        opts_box.append(&open_level_spin);

        // Paste outline on left, generated build output on right
        let panes_box = GtkBox::new(Orientation::Horizontal, 10);
        panes_box.set_vexpand(true);

        let raw_view = TextView::new();
        raw_view.add_css_class("outline-editor");
        raw_view.set_monospace(true);
        raw_view.set_wrap_mode(WrapMode::None);
        raw_view
            .buffer()
            .set_text("Chapter 1 .... 1\n\tSection 1.1 .... 3\n");
        let raw_scroll = ScrolledWindow::builder()
            .hexpand(true)
            .vexpand(true)
            .child(&raw_view)
            .build();

        let output_view = TextView::new();
        output_view.add_css_class("outline-editor");
        output_view.set_monospace(true);
        output_view.set_wrap_mode(WrapMode::None);
        let view_scroll = ScrolledWindow::builder()
            .hexpand(true)
            .vexpand(true)
            .child(&output_view)
            .build();

        let left_col = GtkBox::new(Orientation::Vertical, 4);
        left_col.set_hexpand(true);
        left_col.append(&Label::new(Some("Paste Outline (Tab-indented)")));
        left_col.append(&raw_scroll);

        let right_col = GtkBox::new(Orientation::Vertical, 4);
        right_col.set_hexpand(true);
        right_col.append(&Label::new(Some("Build")));
        right_col.append(&view_scroll);

        panes_box.append(&left_col);
        panes_box.append(&right_col);

        // Bottom action row with font controls aligned to the right
        let action_box = GtkBox::new(Orientation::Horizontal, 10);
        let extract_btn = Button::with_label("Extract Bookmarks");
        let build_btn = Button::with_label("Build");
        let apply_btn = Button::with_label("Apply Bookmarks");

        let spacer = GtkBox::new(Orientation::Horizontal, 0);
        spacer.set_hexpand(true);

        let font_box = GtkBox::new(Orientation::Horizontal, 8);
        font_box.append(&Label::new(Some("Font:")));
        font_box.append(&font_combo);
        font_box.append(&Label::new(Some("Size:")));
        font_box.append(&font_size_spin);

        action_box.append(&extract_btn);
        action_box.append(&build_btn);
        action_box.append(&apply_btn);
        action_box.append(&spacer);
        action_box.append(&font_box);

        let status_label = Label::new(None);
        status_label.set_xalign(0.0);
        status_label.set_wrap(true);

        main_box.append(&grid);
        main_box.append(&opts_box);
        main_box.append(&panes_box);
        main_box.append(&action_box);
        main_box.append(&status_label);

        let current_format = Rc::new(RefCell::new(DocumentFormat::Pdf));

        // Helper closure to apply a page delta either across ALL lines (from_cursor = false)
        // or from the cursor's current line down to the end (from_cursor = true).
        let apply_page_shift = {
            let view = raw_view.clone();
            let buf = raw_view.buffer();
            let status = status_label.clone();
            move |delta: i64, from_cursor: bool, reset_offset_spin: Option<&SpinButton>| {
                if delta == 0 {
                    return;
                }

                let total_lines = buf.line_count().max(1) as usize;
                let cursor_iter = buf.iter_at_offset(buf.cursor_position());
                let cursor_line = cursor_iter.line().max(0) as usize;
                let line_offset = cursor_iter.line_offset().max(0);

                let start_line = if from_cursor { cursor_line } else { 0 };
                let end_line = total_lines.saturating_sub(1);

                let text = buf
                    .text(&buf.start_iter(), &buf.end_iter(), true)
                    .to_string();
                let (updated, _count) = shift_outline_pages(&text, start_line, end_line, delta);
                if updated != text {
                    buf.set_text(&updated);
                }

                // Restore cursor onto its previous line and column (clamped to valid bounds)
                let max_line = (buf.line_count() - 1).max(0);
                let target_line = (cursor_line as i32).min(max_line);
                if let Some(mut restored_iter) = buf.iter_at_line(target_line) {
                    let mut line_end_iter = restored_iter.clone();
                    if !line_end_iter.ends_line() {
                        line_end_iter.forward_to_line_end();
                    }
                    let max_col = line_end_iter.line_offset().max(0);
                    restored_iter.set_line_offset(line_offset.clamp(0, max_col));
                    buf.place_cursor(&restored_iter);
                    view.scroll_mark_onscreen(&buf.get_insert());
                }
                view.grab_focus();

                if let Some(spin) = reset_offset_spin {
                    spin.set_value(0.0);
                }

                status.set_text("");
            }
        };

        // Helper closure to indent or outdent selected lines, or the cursor line when unselected.
        let apply_tab_shift = {
            let view = raw_view.clone();
            let buf = raw_view.buffer();
            let status = status_label.clone();
            move |indent_right: bool| {
                let total_lines = buf.line_count().max(1) as usize;
                let cursor_iter = buf.iter_at_offset(buf.cursor_position());
                let cursor_line = cursor_iter.line().max(0) as usize;
                let line_offset = cursor_iter.line_offset().max(0);

                let (start_line, end_line) = if let Some((sel_start, sel_end)) = buf.selection_bounds() {
                    let s_line = sel_start.line().max(0) as usize;
                    let mut e_line = sel_end.line().max(0) as usize;
                    if sel_end.line_offset() == 0 && e_line > s_line {
                        e_line -= 1;
                    }
                    (s_line, e_line)
                } else {
                    (cursor_line, cursor_line)
                };

                let clamped_start = start_line.min(total_lines.saturating_sub(1));
                let clamped_end = end_line.min(total_lines.saturating_sub(1));
                if clamped_start > clamped_end {
                    return;
                }

                let text = buf
                    .text(&buf.start_iter(), &buf.end_iter(), true)
                    .to_string();
                let updated = shift_lines_tab(&text, clamped_start, clamped_end, indent_right);
                if updated != text {
                    buf.set_text(&updated);
                }

                let max_line = (buf.line_count() - 1).max(0);
                let target_line = (cursor_line as i32).min(max_line);
                if let Some(mut restored_iter) = buf.iter_at_line(target_line) {
                    let mut line_end_iter = restored_iter.clone();
                    if !line_end_iter.ends_line() {
                        line_end_iter.forward_to_line_end();
                    }
                    let max_col = line_end_iter.line_offset().max(0);
                    let adjusted_offset = if (clamped_start..=clamped_end).contains(&cursor_line) {
                        if indent_right {
                            line_offset.saturating_add(1)
                        } else {
                            line_offset.saturating_sub(1)
                        }
                    } else {
                        line_offset
                    }
                    .clamp(0, max_col);

                    restored_iter.set_line_offset(adjusted_offset);
                    buf.place_cursor(&restored_iter);
                    view.scroll_mark_onscreen(&buf.get_insert());
                }

                view.grab_focus();
                status.set_text("");
            }
        };

        {
            let shift_fn = apply_page_shift.clone();
            shift_down_btn.connect_clicked(move |_| shift_fn(1, true, None));
        }

        {
            let shift_fn = apply_page_shift.clone();
            shift_up_btn.connect_clicked(move |_| shift_fn(-1, true, None));
        }

        {
            let tab_fn = apply_tab_shift.clone();
            shift_left_btn.connect_clicked(move |_| tab_fn(false));
        }

        {
            let tab_fn = apply_tab_shift;
            shift_right_btn.connect_clicked(move |_| tab_fn(true));
        }

        {
            let shift_fn = apply_page_shift;
            let spin = offset_spin.clone();
            apply_offset_btn.connect_clicked(move |_| {
                let delta = spin.value().round() as i64;
                shift_fn(delta, false, Some(&spin));
            });
        }

        // Ctrl+Arrow shortcuts + F2 join_lines
        {
            let down_btn = shift_down_btn.clone();
            let up_btn = shift_up_btn.clone();
            let left_btn = shift_left_btn.clone();
            let right_btn = shift_right_btn.clone();
            let view = raw_view.clone();
            let buf = raw_view.buffer();
            let status = status_label.clone();

            let key_controller = EventControllerKey::new();
            key_controller.set_propagation_phase(PropagationPhase::Capture);
            key_controller.connect_key_pressed(move |_, keyval, _, state| {
                let has_ctrl = state.contains(ModifierType::CONTROL_MASK);
                let has_alt = state.contains(ModifierType::ALT_MASK);
                let has_shift = state.contains(ModifierType::SHIFT_MASK);

                if !has_ctrl && !has_alt && !has_shift && keyval == Key::F2 {
                    let cursor_line = buf.iter_at_offset(buf.cursor_position()).line().max(0) as usize;
                    let text = buf
                        .text(&buf.start_iter(), &buf.end_iter(), true)
                        .to_string();

                    let (updated, changed) = join_lines(&text, cursor_line);
                    if changed && updated != text {
                        buf.set_text(&updated);
                        let target_line = (cursor_line.saturating_sub(1) as i32)
                            .min((buf.line_count() - 1).max(0));
                        if let Some(iter) = buf.iter_at_line(target_line) {
                            buf.place_cursor(&iter);
                            view.scroll_mark_onscreen(&buf.get_insert());
                        }
                        view.grab_focus();
                        status.set_text("");
                    }
                    return glib::Propagation::Stop;
                }

                if !has_ctrl || has_alt {
                    return glib::Propagation::Proceed;
                }

                match keyval {
                    Key::Down | Key::KP_Down => {
                        down_btn.emit_clicked();
                        glib::Propagation::Stop
                    }
                    Key::Up | Key::KP_Up => {
                        up_btn.emit_clicked();
                        glib::Propagation::Stop
                    }
                    Key::Left | Key::KP_Left => {
                        left_btn.emit_clicked();
                        glib::Propagation::Stop
                    }
                    Key::Right | Key::KP_Right => {
                        right_btn.emit_clicked();
                        glib::Propagation::Stop
                    }
                    _ => glib::Propagation::Proceed,
                }
            });
            window.add_controller(key_controller);
        }

        // Font family changes (selecting a preset or typing in the entry)
        {
            let settings_cell = settings_state.clone();
            let provider_cell = css_provider.clone();
            let status = status_label.clone();

            font_combo.connect_changed(move |combo| {
                if let Some(entry) = combo.child().and_downcast::<Entry>() {
                    let chosen = entry.text().trim().to_string();
                    if chosen.is_empty() {
                        return;
                    }
                    let mut state = settings_cell.borrow_mut();
                    state.font_family = chosen;
                    apply_font_css(&provider_cell.borrow(), &state);
                    save_settings(&state);
                    status.set_text("");
                }
            });
        }

        if let Some(entry) = font_combo.child().and_downcast::<Entry>() {
            let settings_cell = settings_state.clone();
            let provider_cell = css_provider.clone();
            let status = status_label.clone();

            entry.connect_activate(move |entry| {
                let chosen = entry.text().trim().to_string();
                if chosen.is_empty() {
                    return;
                }
                let mut state = settings_cell.borrow_mut();
                state.font_family = chosen;
                apply_font_css(&provider_cell.borrow(), &state);
                save_settings(&state);
                status.set_text("");
            });
        }

        // Editor font size changes
        {
            let settings_cell = settings_state.clone();
            let provider_cell = css_provider.clone();
            let status = status_label.clone();

            font_size_spin.connect_value_changed(move |spin| {
                let size = (spin.value().round() as u32).clamp(7, 48);
                let mut state = settings_cell.borrow_mut();
                state.font_size_pt = size;
                apply_font_css(&provider_cell.borrow(), &state);
                save_settings(&state);
                status.set_text("");
            });
        }

        // Input file picker
        {
            let win = window.clone();
            let in_entry = input_entry.clone();
            let out_entry = output_entry.clone();
            let combo = format_combo.clone();
            let fmt_cell = current_format.clone();
            input_btn.connect_clicked(move |_| {
                let in_entry = in_entry.clone();
                let out_entry = out_entry.clone();
                let combo = combo.clone();
                let fmt_cell = fmt_cell.clone();
                pick_file(
                    &win,
                    "Select Input PDF or DjVu",
                    FileChooserAction::Open,
                    None,
                    None,
                    move |path| {
                        in_entry.set_text(&path.display().to_string());
                        let is_djvu = path
                            .extension()
                            .and_then(|s| s.to_str())
                            .map(|s| s.eq_ignore_ascii_case("djvu"))
                            .unwrap_or(false);

                        if is_djvu {
                            *fmt_cell.borrow_mut() = DocumentFormat::Djvu;
                            combo.set_active_id(Some("djvu"));
                        } else {
                            *fmt_cell.borrow_mut() = DocumentFormat::Pdf;
                            combo.set_active_id(Some("pdf"));
                        }

                        if out_entry.text().trim().is_empty() {
                            out_entry.set_text(&path.display().to_string());
                        }
                    },
                );
            });
        }

        // Output file picker
        {
            let win = window.clone();
            let in_entry = input_entry.clone();
            let out_entry = output_entry.clone();
            let fmt_cell = current_format.clone();
            output_btn.connect_clicked(move |_| {
                let out_entry = out_entry.clone();
                let initial_folder =
                    initial_save_folder(out_entry.text().as_str(), in_entry.text().as_str());
                let default_name = suggested_filename(
                    out_entry.text().as_str(),
                    in_entry.text().as_str(),
                    *fmt_cell.borrow(),
                );
                pick_file(
                    &win,
                    "Save Output Document As",
                    FileChooserAction::Save,
                    initial_folder.as_deref(),
                    Some(&default_name),
                    move |path| {
                        out_entry.set_text(&path.display().to_string());
                    },
                );
            });
        }

        // Format combo
        {
            let fmt_cell = current_format.clone();
            format_combo.connect_changed(move |combo| {
                if let Some(id) = combo.active_id() {
                    *fmt_cell.borrow_mut() = if id == "djvu" {
                        DocumentFormat::Djvu
                    } else {
                        DocumentFormat::Pdf
                    };
                }
            });
        }

        // Extract Bookmarks button
        {
            let fmt_cell = current_format.clone();
            let buf = raw_view.buffer();
            let build_buf = output_view.buffer();
            let in_entry = input_entry.clone();
            let status = status_label.clone();

            extract_btn.connect_clicked(move |_| {
                let input_path = PathBuf::from(in_entry.text().trim());
                if input_path.as_os_str().is_empty() {
                    status.set_text("Please select an input PDF or DjVu file first.");
                    return;
                }

                let fmt = *fmt_cell.borrow();

                match extract_tabulated_bookmarks(fmt, &input_path, 0, DEFAULT_BASE_LEVEL) {
                    Ok(tabulated) => {
                        buf.set_text(&tabulated);
                        build_buf.set_text("");
                        status.set_text("");
                    }
                    Err(err) => status.set_text(&format!("Extract error: {err}")),
                }
            });
        }

        // Build button
        {
            let fmt_cell = current_format.clone();
            let buf = raw_view.buffer();
            let build_buf = output_view.buffer();
            let status = status_label.clone();

            build_btn.connect_clicked(move |_| {
                let start = buf.start_iter();
                let end = buf.end_iter();
                let text = buf.text(&start, &end, true).to_string();
                let fmt = *fmt_cell.borrow();

                match generate_outline_preview(fmt, &text, 0, DEFAULT_BASE_LEVEL) {
                    Ok(formatted) => {
                        build_buf.set_text(&formatted);
                        status.set_text("");
                    }
                    Err(err) => status.set_text(&format!("Parse error: {err}")),
                }
            });
        }

        // Apply button
        {
            let fmt_cell = current_format.clone();
            let build_buf = output_view.buffer();
            let in_entry = input_entry.clone();
            let out_entry = output_entry.clone();
            let open_s = open_level_spin.clone();
            let status = status_label.clone();

            apply_btn.connect_clicked(move |_| {
                let input_path = PathBuf::from(in_entry.text().trim());
                let output_path = PathBuf::from(out_entry.text().trim());

                if input_path.as_os_str().is_empty() {
                    status.set_text("Please select an input PDF or DjVu file.");
                    return;
                }
                if output_path.as_os_str().is_empty() {
                    status.set_text("Please specify an output file path.");
                    return;
                }

                let start = build_buf.start_iter();
                let end = build_buf.end_iter();
                let formatted_text = build_buf.text(&start, &end, true).to_string();
                let open_level = open_s.value() as i64;
                let fmt = *fmt_cell.borrow();

                match apply_formatted_bookmarks(
                    fmt,
                    &formatted_text,
                    &input_path,
                    &output_path,
                    open_level,
                ) {
                    Ok(_msg) => status.set_text("Done!"),
                    Err(err) => status.set_text(&format!("Error: {err}")),
                }
            });
        }

        window.set_child(Some(&main_box));
        window.present();
    });

    app.run();
}
