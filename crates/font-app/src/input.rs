// Copyright 2026 the FontManager contributors and Zed Industries, Inc.
// SPDX-License-Identifier: Apache-2.0
//
// Licensed under the Apache License, Version 2.0 (the "License");
// you may not use this file except in compliance with the License.
// You may obtain a copy of the License at
//
//     https://www.apache.org/licenses/LICENSE-2.0
//
// Unless required by applicable law or agreed to in writing, software
// distributed under the License is distributed on an "AS IS" BASIS,
// WITHOUT WARRANTIES OR CONDITIONS OF ANY KIND, either express or implied.
// See the License for the specific language governing permissions and
// limitations under the License.
//
// Native input and custom text painting adapted from GPUI's Apache-2.0 example:
// https://docs.rs/crate/gpui-pre/0.3.16/source/examples/input.rs

//! A single-line, native IME-aware input. Call `bind_keys` once during app setup.
//! The transparent 44px row inherits its parent's text color. `InputChanged` is
//! emitted when text changes, including IME preedit and programmatic updates.

use std::ops::Range;

use gpui::{
    App, Bounds, ClipboardItem, Context, CursorStyle, ElementId, ElementInputHandler, Entity,
    EntityInputHandler, EventEmitter, FocusHandle, Focusable, GlobalElementId, KeyBinding,
    LayoutId, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, PaintQuad, Pixels, Point,
    ShapedLine, SharedString, Style, TextRun, UTF16Selection, UnderlineStyle, Window, actions, div,
    fill, point, prelude::*, px, relative, rgba, size,
};
use unicode_segmentation::UnicodeSegmentation;

actions!(
    font_manager_input,
    [
        Backspace,
        Delete,
        Left,
        Right,
        SelectLeft,
        SelectRight,
        SelectAll,
        Home,
        End,
        SelectHome,
        SelectEnd,
        Paste,
        Cut,
        Copy,
        Undo,
        Redo,
    ]
);

/// Register standard editing actions. Ordinary text goes through the platform's
/// `EntityInputHandler`, so Chinese IME composition is never reconstructed from keys.
pub fn bind_keys(cx: &mut App) {
    let context = Some("FontManagerTextInput");
    cx.bind_keys([
        KeyBinding::new("backspace", Backspace, context),
        KeyBinding::new("delete", Delete, context),
        KeyBinding::new("left", Left, context),
        KeyBinding::new("right", Right, context),
        KeyBinding::new("shift-left", SelectLeft, context),
        KeyBinding::new("shift-right", SelectRight, context),
        KeyBinding::new("home", Home, context),
        KeyBinding::new("end", End, context),
        KeyBinding::new("shift-home", SelectHome, context),
        KeyBinding::new("shift-end", SelectEnd, context),
        KeyBinding::new("ctrl-a", SelectAll, context),
        KeyBinding::new("ctrl-c", Copy, context),
        KeyBinding::new("ctrl-x", Cut, context),
        KeyBinding::new("ctrl-v", Paste, context),
        KeyBinding::new("ctrl-z", Undo, context),
        KeyBinding::new("ctrl-y", Redo, context),
        KeyBinding::new("ctrl-shift-z", Redo, context),
        KeyBinding::new("ctrl-insert", Copy, context),
        KeyBinding::new("shift-insert", Paste, context),
        KeyBinding::new("shift-delete", Cut, context),
        KeyBinding::new("cmd-a", SelectAll, context),
        KeyBinding::new("cmd-c", Copy, context),
        KeyBinding::new("cmd-x", Cut, context),
        KeyBinding::new("cmd-v", Paste, context),
        KeyBinding::new("cmd-z", Undo, context),
        KeyBinding::new("cmd-shift-z", Redo, context),
    ]);
}

/// The input's contents changed; read the emitting entity's `text()` for the value.
#[derive(Clone, Copy, Debug)]
pub struct InputChanged;

pub struct TextInput {
    focus_handle: FocusHandle,
    placeholder: SharedString,
    edit: EditState,
    last_layout: Option<ShapedLine>,
    last_bounds: Option<Bounds<Pixels>>,
    scroll_x: Pixels,
    is_selecting: bool,
    needs_platform_sync: bool,
}

impl EventEmitter<InputChanged> for TextInput {}

impl TextInput {
    pub fn new(placeholder: &str, initial: &str, cx: &mut Context<Self>) -> Self {
        Self {
            focus_handle: cx.focus_handle(),
            placeholder: single_line(placeholder).into(),
            edit: EditState::new(initial),
            last_layout: None,
            last_bounds: None,
            scroll_x: px(0.),
            is_selecting: false,
            needs_platform_sync: false,
        }
    }

    pub fn text(&self) -> String {
        self.edit.text.clone()
    }

    /// Replace the value, clear composition, and place the caret at the end.
    /// An unchanged value preserves selection, avoiding feedback-loop cursor jumps.
    pub fn set_text(&mut self, text: &str, cx: &mut Context<Self>) {
        let text = single_line(text);
        if self.edit.text == text {
            return;
        }
        self.edit = EditState::new(&text);
        self.last_layout = None;
        self.needs_platform_sync = true;
        cx.emit(InputChanged);
        cx.notify();
    }

    fn selection_changed(&self, window: &Window, cx: &mut Context<Self>) {
        window.notify_text_selection_changed(&self.focus_handle);
        cx.notify();
    }

    fn text_changed(&mut self, changed: bool, window: &Window, cx: &mut Context<Self>) {
        window.notify_text_input_changed(&self.focus_handle);
        self.needs_platform_sync = false;
        if changed {
            cx.emit(InputChanged);
        }
        cx.notify();
    }

    fn left(&mut self, _: &Left, window: &mut Window, cx: &mut Context<Self>) {
        let offset = if self.edit.selection.is_empty() {
            previous_boundary(&self.edit.text, self.edit.cursor())
        } else {
            self.edit.selection.start
        };
        self.edit.move_to(offset);
        self.selection_changed(window, cx);
    }

    fn right(&mut self, _: &Right, window: &mut Window, cx: &mut Context<Self>) {
        let offset = if self.edit.selection.is_empty() {
            next_boundary(&self.edit.text, self.edit.cursor())
        } else {
            self.edit.selection.end
        };
        self.edit.move_to(offset);
        self.selection_changed(window, cx);
    }

    fn select_left(&mut self, _: &SelectLeft, window: &mut Window, cx: &mut Context<Self>) {
        let offset = previous_boundary(&self.edit.text, self.edit.cursor());
        self.edit.select_to(offset);
        self.selection_changed(window, cx);
    }

    fn select_right(&mut self, _: &SelectRight, window: &mut Window, cx: &mut Context<Self>) {
        let offset = next_boundary(&self.edit.text, self.edit.cursor());
        self.edit.select_to(offset);
        self.selection_changed(window, cx);
    }

    fn home(&mut self, _: &Home, window: &mut Window, cx: &mut Context<Self>) {
        self.edit.move_to(0);
        self.selection_changed(window, cx);
    }

    fn end(&mut self, _: &End, window: &mut Window, cx: &mut Context<Self>) {
        self.edit.move_to(self.edit.text.len());
        self.selection_changed(window, cx);
    }

    fn select_home(&mut self, _: &SelectHome, window: &mut Window, cx: &mut Context<Self>) {
        self.edit.select_to(0);
        self.selection_changed(window, cx);
    }

    fn select_end(&mut self, _: &SelectEnd, window: &mut Window, cx: &mut Context<Self>) {
        self.edit.select_to(self.edit.text.len());
        self.selection_changed(window, cx);
    }

    fn select_all(&mut self, _: &SelectAll, window: &mut Window, cx: &mut Context<Self>) {
        self.edit.move_to(0);
        self.edit.select_to(self.edit.text.len());
        self.selection_changed(window, cx);
    }

    fn backspace(&mut self, _: &Backspace, window: &mut Window, cx: &mut Context<Self>) {
        let mut range = self.edit.selection.clone();
        if range.is_empty() {
            range.start = previous_boundary(&self.edit.text, self.edit.cursor());
        }
        let range = bytes_to_utf16_range(&self.edit.text, range);
        self.replace_text_in_range(Some(range), "", window, cx);
    }

    fn delete(&mut self, _: &Delete, window: &mut Window, cx: &mut Context<Self>) {
        let mut range = self.edit.selection.clone();
        if range.is_empty() {
            range.end = next_boundary(&self.edit.text, self.edit.cursor());
        }
        let range = bytes_to_utf16_range(&self.edit.text, range);
        self.replace_text_in_range(Some(range), "", window, cx);
    }

    fn copy(&mut self, _: &Copy, _: &mut Window, cx: &mut Context<Self>) {
        if !self.edit.selection.is_empty() {
            cx.write_to_clipboard(ClipboardItem::new_string(
                self.edit.text[self.edit.selection.clone()].to_owned(),
            ));
        }
    }

    fn cut(&mut self, _: &Cut, window: &mut Window, cx: &mut Context<Self>) {
        if !self.edit.selection.is_empty() {
            self.copy(&Copy, window, cx);
            self.replace_text_in_range(None, "", window, cx);
        }
    }

    fn paste(&mut self, _: &Paste, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) {
            self.replace_text_in_range(None, &text, window, cx);
        }
    }

    fn undo(&mut self, _: &Undo, window: &mut Window, cx: &mut Context<Self>) {
        let changed = self.edit.undo();
        self.text_changed(changed, window, cx);
    }

    fn redo(&mut self, _: &Redo, window: &mut Window, cx: &mut Context<Self>) {
        let changed = self.edit.redo();
        self.text_changed(changed, window, cx);
    }

    fn mouse_index(&self, position: Point<Pixels>) -> usize {
        let (Some(bounds), Some(line)) = (&self.last_bounds, &self.last_layout) else {
            return 0;
        };
        if self.edit.text.is_empty() || position.y < bounds.top() {
            return 0;
        }
        if position.y > bounds.bottom() {
            return self.edit.text.len();
        }
        let index = line.closest_index_for_x(position.x - bounds.left() + self.scroll_x);
        // Text shaping can expose a scalar boundary inside a combining sequence.
        nearest_boundary(&self.edit.text, index)
    }

    fn on_mouse_down(
        &mut self,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        window.focus(&self.focus_handle, cx);
        self.is_selecting = true;
        let offset = self.mouse_index(event.position);
        if event.modifiers.shift {
            self.edit.select_to(offset);
        } else {
            self.edit.move_to(offset);
        }
        self.selection_changed(window, cx);
    }

    fn on_mouse_up(&mut self, _: &MouseUpEvent, _: &mut Window, _: &mut Context<Self>) {
        self.is_selecting = false;
    }

    fn on_mouse_move(
        &mut self,
        event: &MouseMoveEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.is_selecting {
            self.edit.select_to(self.mouse_index(event.position));
            self.selection_changed(window, cx);
        }
    }
}

impl Focusable for TextInput {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl EntityInputHandler for TextInput {
    fn text_for_range(
        &mut self,
        range_utf16: Range<usize>,
        actual_range: &mut Option<Range<usize>>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<String> {
        let range = utf16_range_to_bytes(&self.edit.text, range_utf16);
        *actual_range = Some(bytes_to_utf16_range(&self.edit.text, range.clone()));
        Some(self.edit.text[range].to_owned())
    }

    fn selected_text_range(
        &mut self,
        _: bool,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        Some(UTF16Selection {
            range: bytes_to_utf16_range(&self.edit.text, self.edit.selection.clone()),
            reversed: self.edit.reversed,
        })
    }

    fn set_selected_text_range(
        &mut self,
        range_utf16: Range<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.edit.selection = utf16_range_to_bytes(&self.edit.text, range_utf16);
        self.edit.reversed = false;
        self.selection_changed(window, cx);
    }

    fn text_length_utf16(&mut self, _: &mut Window, _: &mut Context<Self>) -> Option<usize> {
        Some(self.edit.text.encode_utf16().count())
    }

    fn marked_text_range(&self, _: &mut Window, _: &mut Context<Self>) -> Option<Range<usize>> {
        self.edit
            .marked
            .clone()
            .map(|range| bytes_to_utf16_range(&self.edit.text, range))
    }

    fn unmark_text(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.edit.unmark();
        self.text_changed(false, window, cx);
    }

    fn replace_text_in_range(
        &mut self,
        range_utf16: Option<Range<usize>>,
        new_text: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let changed = self.edit.replace(range_utf16, new_text, false, None);
        self.text_changed(changed, window, cx);
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        range_utf16: Option<Range<usize>>,
        new_text: &str,
        new_selected_range_utf16: Option<Range<usize>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let changed = self
            .edit
            .replace(range_utf16, new_text, true, new_selected_range_utf16);
        self.text_changed(changed, window, cx);
    }

    fn bounds_for_range(
        &mut self,
        range_utf16: Range<usize>,
        bounds: Bounds<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        let line = self.last_layout.as_ref()?;
        if !self.edit.text.is_empty() && line.text.as_ref() != self.edit.text.as_str() {
            return None;
        }
        let range = utf16_range_to_bytes(&self.edit.text, range_utf16);
        let x = |index| {
            (bounds.left() + line.x_for_index(index) - self.scroll_x)
                .max(bounds.left())
                .min(bounds.right())
        };
        Some(Bounds::from_corners(
            point(x(range.start), bounds.top()),
            point(x(range.end), bounds.bottom()),
        ))
    }

    fn selection_bounds_for_range(
        &mut self,
        range_utf16: Range<usize>,
        bounds: Bounds<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Vec<Bounds<Pixels>> {
        self.bounds_for_range(range_utf16, bounds, window, cx)
            .into_iter()
            .collect()
    }

    fn character_index_for_point(
        &mut self,
        position: Point<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<usize> {
        let local = self.last_bounds?.localize(&position)?;
        let line = self.last_layout.as_ref()?;
        if self.edit.text.is_empty() {
            return Some(0);
        }
        if line.text.as_ref() != self.edit.text.as_str() {
            return None;
        }
        let index = line.closest_index_for_x(local.x + self.scroll_x);
        Some(byte_to_utf16(&self.edit.text, index))
    }
}

struct TextElement {
    input: Entity<TextInput>,
}

struct PrepaintState {
    line: Option<ShapedLine>,
    cursor: Option<PaintQuad>,
    selection: Option<PaintQuad>,
    scroll_x: Pixels,
}

impl Element for TextElement {
    type RequestLayoutState = ();
    type PrepaintState = PrepaintState;

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&gpui::InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, ()) {
        let mut style = Style::default();
        style.size.width = relative(1.).into();
        style.size.height = window.line_height().into();
        (window.request_layout(style, [], cx), ())
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&gpui::InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) -> PrepaintState {
        let input = self.input.read(cx);
        let style = window.text_style();
        let display: SharedString = if input.edit.text.is_empty() {
            input.placeholder.clone()
        } else {
            input.edit.text.clone().into()
        };
        let mut color = style.color;
        if input.edit.text.is_empty() {
            color.a *= 0.45;
        }
        let run = TextRun {
            len: display.len(),
            font: style.font(),
            color,
            background_color: None,
            underline: None,
            strikethrough: None,
        };
        let runs = if let Some(marked) = &input.edit.marked {
            vec![
                TextRun {
                    len: marked.start,
                    ..run.clone()
                },
                TextRun {
                    len: marked.len(),
                    underline: Some(UnderlineStyle {
                        color: Some(color),
                        thickness: px(1.),
                        wavy: false,
                    }),
                    ..run.clone()
                },
                TextRun {
                    len: display.len() - marked.end,
                    ..run
                },
            ]
            .into_iter()
            .filter(|run| run.len > 0)
            .collect()
        } else {
            vec![run]
        };
        let line = window.text_system().shape_line(
            display,
            style.font_size.to_pixels(window.rem_size()),
            &runs,
            None,
        );
        let cursor_x = line.x_for_index(input.edit.cursor());
        let max_scroll = if input.edit.text.is_empty() {
            px(0.)
        } else {
            (line.width - bounds.size.width + px(2.)).max(px(0.))
        };
        let mut scroll_x = input.scroll_x.min(max_scroll);
        if cursor_x < scroll_x {
            scroll_x = cursor_x;
        }
        if cursor_x - scroll_x > bounds.size.width - px(2.) {
            scroll_x = (cursor_x - bounds.size.width + px(2.)).max(px(0.));
        }
        let origin_x = bounds.left() - scroll_x;
        let focused = input.focus_handle.is_focused(window);
        let selection = (focused && !input.edit.selection.is_empty()).then(|| {
            fill(
                Bounds::from_corners(
                    point(
                        origin_x + line.x_for_index(input.edit.selection.start),
                        bounds.top(),
                    ),
                    point(
                        origin_x + line.x_for_index(input.edit.selection.end),
                        bounds.bottom(),
                    ),
                ),
                rgba(0x5b8def40),
            )
        });
        let cursor = (focused && input.edit.selection.is_empty()).then(|| {
            fill(
                Bounds::new(
                    point(origin_x + cursor_x, bounds.top()),
                    size(px(1.5), bounds.size.height),
                ),
                style.color,
            )
        });
        PrepaintState {
            line: Some(line),
            cursor,
            selection,
            scroll_x,
        }
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&gpui::InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut (),
        prepaint: &mut PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        let focus_handle = self.input.read(cx).focus_handle.clone();
        window.handle_input(
            &focus_handle,
            ElementInputHandler::new(bounds, self.input.clone()),
            cx,
        );
        if let Some(selection) = prepaint.selection.take() {
            window.paint_quad(selection);
        }
        let Some(line) = prepaint.line.take() else {
            return;
        };
        let origin = point(bounds.left() - prepaint.scroll_x, bounds.top());
        let _ = line.paint(
            origin,
            window.line_height(),
            gpui::TextAlign::Left,
            None,
            window,
            cx,
        );
        if let Some(cursor) = prepaint.cursor.take() {
            window.paint_quad(cursor);
        }
        self.input.update(cx, |input, _| {
            input.last_layout = Some(line);
            input.last_bounds = Some(bounds);
            input.scroll_x = prepaint.scroll_x;
            if input.needs_platform_sync {
                window.notify_text_input_changed(&input.focus_handle);
                input.needs_platform_sync = false;
            }
        });
    }
}

impl Render for TextInput {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .w_full()
            .min_w_0()
            .h(px(44.))
            .flex()
            .items_center()
            .px(px(12.))
            .font_family("Segoe UI")
            .text_size(px(14.))
            .line_height(px(22.))
            .overflow_hidden()
            .key_context("FontManagerTextInput")
            .track_focus(&self.focus_handle)
            .cursor(CursorStyle::IBeam)
            .on_action(cx.listener(Self::backspace))
            .on_action(cx.listener(Self::delete))
            .on_action(cx.listener(Self::left))
            .on_action(cx.listener(Self::right))
            .on_action(cx.listener(Self::select_left))
            .on_action(cx.listener(Self::select_right))
            .on_action(cx.listener(Self::select_all))
            .on_action(cx.listener(Self::home))
            .on_action(cx.listener(Self::end))
            .on_action(cx.listener(Self::select_home))
            .on_action(cx.listener(Self::select_end))
            .on_action(cx.listener(Self::paste))
            .on_action(cx.listener(Self::copy))
            .on_action(cx.listener(Self::cut))
            .on_action(cx.listener(Self::undo))
            .on_action(cx.listener(Self::redo))
            .on_mouse_down(MouseButton::Left, cx.listener(Self::on_mouse_down))
            .on_mouse_up(MouseButton::Left, cx.listener(Self::on_mouse_up))
            .on_mouse_up_out(MouseButton::Left, cx.listener(Self::on_mouse_up))
            .on_mouse_move(cx.listener(Self::on_mouse_move))
            .child(
                div()
                    .w_full()
                    .min_w_0()
                    .overflow_hidden()
                    .child(TextElement { input: cx.entity() }),
            )
    }
}

// Internal offsets are UTF-8 bytes; platform-facing offsets are UTF-16 code units.
#[derive(Debug)]
struct EditSnapshot {
    text: String,
    selection: Range<usize>,
    reversed: bool,
}

#[derive(Debug)]
struct EditState {
    text: String,
    selection: Range<usize>,
    reversed: bool,
    marked: Option<Range<usize>>,
    undo: Vec<EditSnapshot>,
    redo: Vec<EditSnapshot>,
    composition: Option<EditSnapshot>,
}

impl EditState {
    fn new(text: &str) -> Self {
        let text = single_line(text);
        let end = text.len();
        Self {
            text,
            selection: end..end,
            reversed: false,
            marked: None,
            undo: Vec::new(),
            redo: Vec::new(),
            composition: None,
        }
    }

    fn snapshot(&self) -> EditSnapshot {
        EditSnapshot {
            text: self.text.clone(),
            selection: self.selection.clone(),
            reversed: self.reversed,
        }
    }

    fn restore(&mut self, snapshot: EditSnapshot) {
        self.text = snapshot.text;
        self.selection = snapshot.selection;
        self.reversed = snapshot.reversed;
        self.marked = None;
        self.composition = None;
    }

    fn commit_undo(&mut self, before: EditSnapshot) {
        if self.text == before.text {
            return;
        }
        self.redo.clear();
        self.undo.push(before);
        if self.undo.len() > 100 {
            self.undo.remove(0);
        }
    }

    fn unmark(&mut self) {
        self.marked = None;
        if let Some(before) = self.composition.take() {
            self.commit_undo(before);
        }
    }

    fn undo(&mut self) -> bool {
        // An unfinished IME candidate is canceled as one composition, not retained
        // as a redo value that could later resurrect partial romanized input.
        if let Some(before) = self.composition.take() {
            let changed = self.text != before.text;
            self.restore(before);
            return changed;
        }
        let Some(before) = self.undo.pop() else {
            return false;
        };
        self.redo.push(self.snapshot());
        self.restore(before);
        true
    }

    fn redo(&mut self) -> bool {
        if self.composition.is_some() {
            return false;
        }
        let Some(after) = self.redo.pop() else {
            return false;
        };
        self.undo.push(self.snapshot());
        self.restore(after);
        true
    }

    fn cursor(&self) -> usize {
        if self.reversed {
            self.selection.start
        } else {
            self.selection.end
        }
    }

    fn move_to(&mut self, offset: usize) {
        self.selection = offset..offset;
        self.reversed = false;
    }

    fn select_to(&mut self, offset: usize) {
        let anchor = if self.reversed {
            self.selection.end
        } else {
            self.selection.start
        };
        self.selection = anchor.min(offset)..anchor.max(offset);
        self.reversed = offset < anchor;
    }

    fn replace(
        &mut self,
        range_utf16: Option<Range<usize>>,
        new_text: &str,
        mark: bool,
        selected_utf16: Option<Range<usize>>,
    ) -> bool {
        let before = self.snapshot();
        if mark && self.composition.is_none() {
            self.composition = Some(self.snapshot());
        }
        let range = range_utf16
            .map(|range| utf16_range_to_bytes(&self.text, range))
            .or_else(|| self.marked.clone())
            .unwrap_or_else(|| self.selection.clone());
        let inserted = single_line(new_text);
        let changed = self.text[range.clone()] != inserted;
        self.text.replace_range(range.clone(), &inserted);
        let end = range.start + inserted.len();
        self.selection = if mark {
            selected_utf16
                .map(|selected| {
                    let selected = utf16_range_to_bytes(&inserted, selected);
                    range.start + selected.start..range.start + selected.end
                })
                .unwrap_or(end..end)
        } else {
            end..end
        };
        self.reversed = false;
        self.marked = (mark && !inserted.is_empty()).then_some(range.start..end);
        if !mark {
            let before = self.composition.take().unwrap_or(before);
            self.commit_undo(before);
        }
        changed
    }
}

fn single_line(text: &str) -> String {
    // One UTF-16 unit stays one unit, even for CRLF, preserving IME offsets.
    text.chars()
        .map(|ch| match ch {
            '\r' | '\n' | '\t' | '\u{2028}' | '\u{2029}' => ' ',
            ch => ch,
        })
        .collect()
}

fn utf16_to_byte(text: &str, offset: usize, round_up: bool) -> usize {
    let mut units = 0;
    for (byte, ch) in text.char_indices() {
        if units == offset {
            return byte;
        }
        let end = units + ch.len_utf16();
        if offset < end {
            return if round_up { byte + ch.len_utf8() } else { byte };
        }
        units = end;
    }
    text.len()
}

fn utf16_range_to_bytes(text: &str, range: Range<usize>) -> Range<usize> {
    let start = range.start.min(range.end);
    let end = range.start.max(range.end);
    let byte_start = utf16_to_byte(text, start, false);
    let byte_end = if start == end {
        byte_start
    } else {
        utf16_to_byte(text, end, true)
    };
    byte_start..byte_end
}

fn byte_to_utf16(text: &str, offset: usize) -> usize {
    let mut end = offset.min(text.len());
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    text[..end].encode_utf16().count()
}

fn bytes_to_utf16_range(text: &str, range: Range<usize>) -> Range<usize> {
    byte_to_utf16(text, range.start)..byte_to_utf16(text, range.end)
}

fn previous_boundary(text: &str, offset: usize) -> usize {
    text.grapheme_indices(true)
        .rev()
        .find_map(|(index, _)| (index < offset).then_some(index))
        .unwrap_or(0)
}

fn next_boundary(text: &str, offset: usize) -> usize {
    text.grapheme_indices(true)
        .find_map(|(index, _)| (index > offset).then_some(index))
        .unwrap_or(text.len())
}

fn nearest_boundary(text: &str, offset: usize) -> usize {
    let offset = offset.min(text.len());
    text.grapheme_indices(true)
        .map(|(index, _)| index)
        .chain([text.len()])
        .min_by_key(|index| index.abs_diff(offset))
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn utf16_round_trips_chinese_emoji_and_combining_characters() {
        let text = "中😀e\u{301}文";
        for byte in text
            .char_indices()
            .map(|(index, _)| index)
            .chain([text.len()])
        {
            let units = byte_to_utf16(text, byte);
            assert_eq!(utf16_to_byte(text, units, false), byte);
            assert_eq!(utf16_to_byte(text, units, true), byte);
        }
        assert_eq!(&text[utf16_range_to_bytes(text, 1..3)], "😀");
    }

    #[test]
    fn partial_surrogate_and_out_of_bounds_requests_are_safe() {
        let text = "中😀文";
        assert_eq!(utf16_range_to_bytes(text, 2..2), 3..3);
        assert_eq!(utf16_range_to_bytes(text, 2..3), 3..7);
        assert_eq!(utf16_range_to_bytes(text, 1..2), 3..7);
        assert_eq!(utf16_range_to_bytes(text, 500..800), text.len()..text.len());
        // IME selection input may be reversed; this range is data, not an iterator.
        let reversed = Range { start: 4, end: 1 };
        assert_eq!(&text[utf16_range_to_bytes(text, reversed)], "😀文");
    }

    #[test]
    fn grapheme_navigation_keeps_accents_and_family_emoji_whole() {
        let text = "中e\u{301}👨‍👩‍👧‍👦文";
        let boundaries = [
            0,
            "中".len(),
            "中e\u{301}".len(),
            text.len() - "文".len(),
            text.len(),
        ];
        for pair in boundaries.windows(2) {
            assert_eq!(next_boundary(text, pair[0]), pair[1]);
            assert_eq!(previous_boundary(text, pair[1]), pair[0]);
        }
        assert_eq!(previous_boundary(text, 0), 0);
        assert_eq!(next_boundary(text, text.len()), text.len());
    }

    #[test]
    fn ime_replaces_marked_text_and_uses_insertion_relative_utf16_selection() {
        let mut edit = EditState::new("A😀Z");
        edit.move_to(1);
        edit.replace(None, "ni", true, Some(2..2));
        assert_eq!(edit.text, "Ani😀Z");
        assert_eq!(edit.marked, Some(1..3));
        edit.replace(None, "你😀", true, Some(1..3));
        assert_eq!(edit.text, "A你😀😀Z");
        assert_eq!(&edit.text[edit.selection.clone()], "😀");
        assert_eq!(edit.marked, Some(1..8));
        edit.replace(None, "你好", false, None);
        assert_eq!(edit.text, "A你好😀Z");
        assert_eq!(edit.selection, 7..7);
        assert_eq!(edit.marked, None);
    }

    #[test]
    fn selection_anchor_survives_crossing_in_both_directions() {
        let mut edit = EditState::new("abcd");
        edit.move_to(2);
        edit.select_to(0);
        assert_eq!(edit.selection, 0..2);
        assert!(edit.reversed);
        edit.select_to(4);
        assert_eq!(edit.selection, 2..4);
        assert!(!edit.reversed);
        edit.select_to(1);
        assert_eq!(edit.selection, 1..2);
        assert!(edit.reversed);
    }

    #[test]
    fn undo_restores_chinese_selection_direction_and_redo_restores_paste() {
        let mut edit = EditState::new("前😀后");
        edit.select_to("前".len());
        edit.replace(None, "中文", false, None);
        assert_eq!(edit.text, "前中文");
        assert!(edit.undo());
        assert_eq!(edit.text, "前😀后");
        assert_eq!(edit.selection, "前".len().."前😀后".len());
        assert!(edit.reversed);
        assert!(edit.redo());
        assert_eq!(edit.text, "前中文");
        assert_eq!(edit.selection, edit.text.len()..edit.text.len());
        assert!(!edit.reversed);
    }

    #[test]
    fn ime_candidates_commit_as_one_reversible_edit_even_if_final_text_is_unchanged() {
        let mut edit = EditState::new("A😀Z");
        edit.move_to(1);
        edit.replace(None, "ni", true, Some(2..2));
        edit.replace(None, "你好", true, Some(2..2));
        assert!(!edit.replace(None, "你好", false, None));
        assert_eq!(edit.text, "A你好😀Z");
        assert!(edit.undo());
        assert_eq!(edit.text, "A😀Z");
        assert_eq!(edit.selection, 1..1);
        assert!(edit.redo());
        assert_eq!(edit.text, "A你好😀Z");
        assert_eq!(edit.marked, None);
    }

    #[test]
    fn unmark_commits_one_undo_step_without_final_replacement() {
        let mut edit = EditState::new("搜");
        edit.replace(None, "字体", true, None);
        edit.unmark();
        assert!(edit.undo());
        assert_eq!(edit.text, "搜");
        assert!(edit.redo());
        assert_eq!(edit.text, "搜字体");
        assert_eq!(edit.marked, None);
    }

    #[test]
    fn undo_during_composition_never_redoes_uncommitted_candidates() {
        let mut edit = EditState::new("前");
        edit.replace(None, "文", false, None);
        edit.replace(None, "zi", true, Some(2..2));
        assert!(edit.undo());
        assert_eq!(edit.text, "前文");
        assert_eq!(edit.marked, None);
        assert!(!edit.redo());
        assert!(edit.undo());
        assert_eq!(edit.text, "前");
    }

    #[test]
    fn editing_after_undo_discards_the_old_redo_branch() {
        let mut edit = EditState::new("原文");
        edit.replace(Some(0..2), "替换", false, None);
        assert!(edit.undo());
        edit.replace(None, "新", false, None);
        assert_eq!(edit.text, "原文新");
        assert!(!edit.redo());
        assert!(edit.undo());
        assert_eq!(edit.text, "原文");
    }

    #[test]
    fn undo_of_whole_grapheme_deletion_restores_the_original_caret() {
        let mut edit = EditState::new("中e\u{301}😀");
        let end = edit.cursor();
        let start = previous_boundary(&edit.text, end);
        let range = bytes_to_utf16_range(&edit.text, start..end);
        edit.replace(Some(range), "", false, None);
        assert_eq!(edit.text, "中e\u{301}");
        assert!(edit.undo());
        assert_eq!(edit.text, "中e\u{301}😀");
        assert_eq!(edit.selection, end..end);
        assert!(edit.redo());
        assert_eq!(edit.text, "中e\u{301}");
    }

    #[test]
    fn native_range_replacement_overrides_selection_and_composition() {
        let mut edit = EditState::new("中😀文");
        edit.replace(Some(1..3), "a\r\nb\t", true, Some(99..100));
        assert_eq!(edit.text, "中a  b 文");
        assert_eq!(edit.selection, 8..8);
        assert_eq!(edit.marked, Some(3..8));
        edit.replace(Some(0..1), "首", false, None);
        assert_eq!(edit.text, "首a  b 文");
        assert_eq!(edit.marked, None);
    }
}
