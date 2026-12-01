use super::{any_ref, button, format_count, secondary_label, Delegate, MAX_VISIBLE_COLUMNS};
use crate::selection::Cell;
use editable_csv_core::CsvDocument;
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, Sel};
use objc2::{sel, DefinedClass, MainThreadOnly};
use objc2_app_kit::{
    NSAccessibility, NSBox, NSBoxType, NSButton, NSColor, NSImage, NSSearchField, NSTextField,
    NSView,
};
use objc2_foundation::{MainThreadMarker, NSPoint, NSRect, NSSize, NSString, NSTimer};
use std::ptr;
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc,
};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

const FIND_BAR_HEIGHT: f64 = 38.0;
const SEARCH_DEBOUNCE: Duration = Duration::from_millis(100);

pub(crate) struct FindBar {
    view: Retained<NSView>,
    field: Retained<NSSearchField>,
    status: Retained<NSTextField>,
    previous: Retained<NSButton>,
    next: Retained<NSButton>,
    close: Retained<NSButton>,
    separator: Retained<NSBox>,
}

#[derive(PartialEq, Eq)]
struct FindKey {
    revision: u64,
    query: String,
}

#[derive(Default)]
pub(crate) struct FindState {
    key: Option<FindKey>,
    result: FindResult,
    timer: Option<Retained<NSTimer>>,
}

#[derive(Default)]
enum FindResult {
    #[default]
    Idle,
    Pending {
        phase: FindPhase,
        preferred: Option<Cell>,
        activate: bool,
    },
    Ready {
        matches: Vec<Cell>,
        index: usize,
    },
    Unavailable,
}

impl FindResult {
    fn current(&self) -> Option<Cell> {
        match self {
            Self::Ready { matches, index } => matches.get(*index).copied(),
            _ => None,
        }
    }
}

enum FindPhase {
    Waiting(Instant),
    Searching(FindWork),
}

struct FindWork {
    handle: Option<JoinHandle<Option<Vec<Cell>>>>,
    canceled: Arc<AtomicBool>,
}

impl FindWork {
    fn start(document: CsvDocument, query: String) -> Option<Self> {
        let canceled = Arc::new(AtomicBool::new(false));
        let worker_cancel = Arc::clone(&canceled);
        let handle = thread::Builder::new()
            .name("editable-find".into())
            .spawn(move || search(&document, &query, &worker_cancel))
            .ok()?;
        Some(Self {
            handle: Some(handle),
            canceled,
        })
    }

    fn take_result(&mut self) -> Option<FindResult> {
        let handle = self.handle.as_ref()?;
        if !handle.is_finished() {
            return None;
        }
        Some(
            self.handle
                .take()
                .and_then(|handle| handle.join().ok().flatten())
                .map_or(FindResult::Unavailable, |matches| FindResult::Ready {
                    matches,
                    index: 0,
                }),
        )
    }
}

impl Drop for FindWork {
    fn drop(&mut self) {
        self.canceled.store(true, Ordering::Relaxed);
    }
}

fn search(document: &CsvDocument, query: &str, canceled: &AtomicBool) -> Option<Vec<Cell>> {
    let mut matches = Vec::new();
    for row in 0..document.row_count() {
        if canceled.load(Ordering::Relaxed) {
            return None;
        }
        for (column, value) in document
            .row_cells(row)
            .take(MAX_VISIBLE_COLUMNS)
            .enumerate()
        {
            if value.to_lowercase().contains(query) {
                matches.push(Cell { row, column });
            }
        }
    }
    Some(matches)
}

impl Delegate {
    pub(crate) fn present_find_panel(&self) {
        let Some(window) = self.ivars().window.get() else {
            return;
        };
        let Some(content) = window.contentView() else {
            return;
        };
        let bar = self.ivars().find_bar.get_or_init(|| {
            let bar = self.build_find_bar();
            content.addSubview(&bar.view);
            bar
        });
        bar.view.setHidden(false);
        self.layout_main_views();
        window.makeFirstResponder(Some(&bar.field));
        unsafe { bar.field.selectText(None) };
        self.request_find(true);
        self.update_find_controls();
        self.refresh_table();
    }

    fn build_find_bar(&self) -> FindBar {
        let mtm = self.mtm();
        let target = unsafe { any_ref(self) };
        let view = NSView::initWithFrame(NSView::alloc(mtm), NSRect::ZERO);
        let field = NSSearchField::initWithFrame(NSSearchField::alloc(mtm), NSRect::ZERO);
        field.setPlaceholderString(Some(&NSString::from_str("Find in Table")));
        field.setSendsWholeSearchString(true);
        unsafe {
            field.setDelegate(Some(objc2::runtime::ProtocolObject::from_ref(self)));
            field.setTarget(Some(target));
            field.setAction(Some(sel!(findNext:)));
        }

        let status = secondary_label("", mtm, 0.0, 0.0, 0.0);
        let previous = find_button(
            mtm,
            target,
            sel!(findPrevious:),
            "chevron.up",
            "Previous Match",
            "↑",
        );
        let next = find_button(
            mtm,
            target,
            sel!(findNext:),
            "chevron.down",
            "Next Match",
            "↓",
        );
        let close = find_button(mtm, target, sel!(closeFind:), "xmark", "Close Find", "×");
        let separator = NSBox::initWithFrame(NSBox::alloc(mtm), NSRect::ZERO);
        separator.setBoxType(NSBoxType::Custom);
        separator.setTransparent(false);
        separator.setBorderWidth(0.0);
        separator.setFillColor(&NSColor::separatorColor());

        view.addSubview(&field);
        view.addSubview(&status);
        view.addSubview(&previous);
        view.addSubview(&next);
        view.addSubview(&close);
        view.addSubview(&separator);
        FindBar {
            view,
            field,
            status,
            previous,
            next,
            close,
            separator,
        }
    }

    pub(crate) fn find_bar_height(&self) -> f64 {
        if self
            .ivars()
            .find_bar
            .get()
            .is_some_and(|bar| !bar.view.isHidden())
        {
            FIND_BAR_HEIGHT
        } else {
            0.0
        }
    }

    pub(crate) fn layout_find_bar(&self, width: f64, top: f64) {
        let Some(bar) = self.ivars().find_bar.get() else {
            return;
        };
        bar.view
            .setFrame(rect(0.0, top - FIND_BAR_HEIGHT, width, FIND_BAR_HEIGHT));
        let field_width = (width - 302.0).clamp(100.0, 340.0);
        bar.field.setFrame(rect(12.0, 7.0, field_width, 24.0));
        let controls_start = 20.0 + field_width;
        bar.previous.setFrame(rect(controls_start, 7.0, 32.0, 24.0));
        bar.next
            .setFrame(rect(controls_start + 36.0, 7.0, 32.0, 24.0));
        bar.status
            .setFrame(rect(controls_start + 79.0, 9.0, 155.0, 20.0));
        bar.close.setFrame(rect(width - 43.0, 7.0, 32.0, 24.0));
        bar.separator.setFrame(rect(0.0, 0.0, width, 1.0));
    }

    pub(crate) fn dismiss_find_bar(&self) -> bool {
        let Some(bar) = self.ivars().find_bar.get() else {
            return false;
        };
        if bar.view.isHidden() {
            return false;
        }
        bar.view.setHidden(true);
        {
            let mut state = self.ivars().find_state.borrow_mut();
            if matches!(state.result, FindResult::Pending { .. }) {
                state.key = None;
                state.result = FindResult::Idle;
            }
            stop_timer(&mut state);
        }
        if let (Some(window), Some(table)) = (self.ivars().window.get(), self.ivars().table.get()) {
            window.makeFirstResponder(Some(table));
        }
        self.layout_main_views();
        self.refresh_table();
        true
    }

    pub(crate) fn find_field_matches(&self, field: &NSTextField) -> bool {
        self.ivars()
            .find_bar
            .get()
            .is_some_and(|bar| !bar.view.isHidden() && ptr::eq::<NSTextField>(&**bar.field, field))
    }

    pub(crate) fn update_find_query_from_field(&self, _field: &NSTextField) {
        if self.request_find(true) {
            self.refresh_table();
        }
    }

    pub(crate) fn refresh_find_matches(&self) {
        self.request_find(false);
    }

    fn request_find(&self, activate: bool) -> bool {
        let Some(bar) = self.ivars().find_bar.get() else {
            return false;
        };
        if bar.view.isHidden() {
            return false;
        }
        let key = FindKey {
            query: bar.field.stringValue().to_string().trim().to_lowercase(),
            revision: self.ivars().state.borrow().document_revision(),
        };
        {
            let mut state = self.ivars().find_state.borrow_mut();
            if state.key.as_ref() == Some(&key) {
                return false;
            }
            state.result = if key.query.is_empty() {
                stop_timer(&mut state);
                FindResult::Idle
            } else {
                if state.timer.is_none() {
                    state.timer = Some(unsafe {
                        NSTimer::scheduledTimerWithTimeInterval_target_selector_userInfo_repeats(
                            0.025,
                            any_ref(self),
                            sel!(pollFind:),
                            None,
                            true,
                        )
                    });
                }
                FindResult::Pending {
                    phase: FindPhase::Waiting(Instant::now() + SEARCH_DEBOUNCE),
                    preferred: state.result.current(),
                    activate,
                }
            };
            state.key = Some(key);
        }
        self.update_find_controls();
        true
    }

    pub(crate) fn poll_find_work(&self) {
        self.refresh_find_matches();
        let activate = {
            let mut state = self.ivars().find_state.borrow_mut();
            let FindState { key, result, .. } = &mut *state;
            let FindResult::Pending {
                phase,
                preferred,
                activate,
            } = result
            else {
                stop_timer(&mut state);
                return;
            };
            let mut complete = match phase {
                FindPhase::Waiting(deadline) if *deadline <= Instant::now() => {
                    let document = self.ivars().state.borrow().document.clone();
                    if let Some(work) = document
                        .and_then(|document| FindWork::start(document, key.as_ref()?.query.clone()))
                    {
                        *phase = FindPhase::Searching(work);
                        return;
                    }
                    FindResult::Unavailable
                }
                FindPhase::Waiting(_) => return,
                FindPhase::Searching(work) => {
                    let Some(complete) = work.take_result() else {
                        return;
                    };
                    complete
                }
            };
            if let FindResult::Ready { matches, index } = &mut complete {
                *index = preferred
                    .and_then(|cell| matches.binary_search(&cell).ok())
                    .unwrap_or(0);
            }
            let activate = *activate;
            *result = complete;
            stop_timer(&mut state);
            activate
        };
        self.update_find_controls();
        if activate {
            self.activate_current_match();
        } else {
            self.refresh_table();
        }
    }

    pub(crate) fn step_find_match(&self, delta: isize) {
        if self.find_bar_height() == 0.0 {
            self.present_find_panel();
            return;
        }
        if self.request_find(true) {
            self.refresh_table();
        }
        {
            let mut state = self.ivars().find_state.borrow_mut();
            let FindResult::Ready { matches, index } = &mut state.result else {
                return;
            };
            if matches.is_empty() {
                return;
            }
            let count = matches.len();
            *index = if delta < 0 {
                index.checked_sub(1).unwrap_or(count - 1)
            } else {
                (*index + 1) % count
            };
        }
        self.update_find_controls();
        self.activate_current_match();
    }

    fn update_find_controls(&self) {
        let Some(bar) = self.ivars().find_bar.get() else {
            return;
        };
        let state = self.ivars().find_state.borrow();
        let (status, has_matches) = match &state.result {
            FindResult::Idle => (String::new(), false),
            FindResult::Pending { .. } => ("Searching…".into(), false),
            FindResult::Unavailable => ("Search unavailable".into(), false),
            FindResult::Ready { matches, .. } if matches.is_empty() => ("No matches".into(), false),
            FindResult::Ready { matches, index } => (
                format!(
                    "{} of {}",
                    format_count(*index + 1),
                    format_count(matches.len())
                ),
                true,
            ),
        };
        bar.status.setStringValue(&NSString::from_str(&status));
        bar.previous.setEnabled(has_matches);
        bar.next.setEnabled(has_matches);
    }

    fn activate_current_match(&self) {
        let current = self.ivars().find_state.borrow().result.current();
        if let Some(cell) = current {
            let mut state = self.ivars().state.borrow_mut();
            let row = cell.row + state.header_row_count();
            state.select_cell(row, cell.column);
        }
        self.refresh_table();
    }

    pub(crate) fn find_cell_state(&self, cell: Cell) -> (bool, bool) {
        if self.find_bar_height() == 0.0 {
            return (false, false);
        }
        let state = self.ivars().find_state.borrow();
        match &state.result {
            FindResult::Ready { matches, index } => match matches.binary_search(&cell) {
                Ok(match_index) => (true, match_index == *index),
                Err(_) => (false, false),
            },
            _ => (false, false),
        }
    }
}

fn stop_timer(state: &mut FindState) {
    if let Some(timer) = state.timer.take() {
        timer.invalidate();
    }
}

fn rect(x: f64, y: f64, width: f64, height: f64) -> NSRect {
    NSRect::new(NSPoint::new(x, y), NSSize::new(width, height))
}

fn find_button(
    mtm: MainThreadMarker,
    target: &AnyObject,
    action: Sel,
    symbol: &str,
    label: &str,
    fallback: &str,
) -> Retained<NSButton> {
    let control = button(fallback, target, action, mtm, 0.0, 0.0, 32.0);
    let label = NSString::from_str(label);
    if let Some(image) = NSImage::imageWithSystemSymbolName_accessibilityDescription(
        &NSString::from_str(symbol),
        Some(&label),
    ) {
        control.setImage(Some(&image));
        control.setTitle(&NSString::from_str(""));
    }
    control.setToolTip(Some(&label));
    control.setAccessibilityLabel(Some(&label));
    control
}
