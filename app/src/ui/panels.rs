use super::*;
use editable_csv_core::{FilterOperator, FilterRule, SortDirection, SortKey};
use objc2::ffi::NSInteger;
use objc2::rc::Retained;
use objc2::{sel, DefinedClass, MainThreadOnly};
use objc2_app_kit::{
    NSApplication, NSBackingStoreType, NSButton, NSColor, NSControlStateValueOff,
    NSControlStateValueOn, NSPopUpButton, NSScrollView, NSScrollerStyle, NSTextField, NSView,
    NSWindow, NSWindowStyleMask,
};
use objc2_foundation::{NSPoint, NSRect, NSSize, NSString};

const FORMAT_SIZE: NSSize = NSSize::new(360.0, 190.0);
const SORT_FILTER_WIDTH: f64 = 620.0;
const PANEL_INSET: f64 = 18.0;
const RULE_HEIGHT: f64 = 24.0;
const RULE_GAP: f64 = 6.0;
const SORT_FILTER_FOOTER_HEIGHT: f64 = 64.0;

// The auxiliary Formatting and Sort & Filter panels. Each owns its
// control widgets, builds its window, and collects edits back into the state.

pub(crate) struct SortRuleControls {
    column: Retained<NSPopUpButton>,
    direction: Retained<NSPopUpButton>,
}

pub(crate) struct FilterRuleControls {
    column: Retained<NSPopUpButton>,
    operator: Retained<NSPopUpButton>,
    value: Retained<NSTextField>,
}

pub(crate) struct SortFilterPanel {
    pub(crate) window: Retained<NSWindow>,
    sort_rows: Vec<SortRuleControls>,
    filter_rows: Vec<FilterRuleControls>,
    pub(crate) error_label: Retained<NSTextField>,
}

pub(crate) struct FormattingPanel {
    header: Retained<NSButton>,
    skip_rows: Retained<NSTextField>,
    delimiter: Retained<NSPopUpButton>,
    custom_delimiter: Retained<NSTextField>,
    pub(crate) error_label: Retained<NSTextField>,
}

impl Delegate {
    pub(crate) fn present_formatting_panel(&self) {
        if let Some(window) = self.ivars().window.get() {
            unsafe { window.endEditingFor(None) };
        }
        let mtm = self.mtm();
        let window = unsafe {
            NSWindow::initWithContentRect_styleMask_backing_defer(
                NSWindow::alloc(mtm),
                NSRect::new(NSPoint::new(0.0, 0.0), FORMAT_SIZE),
                NSWindowStyleMask::Titled,
                NSBackingStoreType::Buffered,
                false,
            )
        };
        unsafe { window.setReleasedWhenClosed(false) };
        window.setTitle(&NSString::from_str("Formatting"));

        let panel = self.build_formatting_panel(window.clone(), "");
        self.ivars().formatting_panel.replace(Some(panel));

        window.center();
        window.makeKeyAndOrderFront(None);
        NSApplication::sharedApplication(mtm).runModalForWindow(&window);
        window.orderOut(None);
        self.ivars().formatting_panel.replace(None);
    }

    pub(crate) fn build_formatting_panel(
        &self,
        window: Retained<NSWindow>,
        error: &str,
    ) -> FormattingPanel {
        let mtm = self.mtm();
        let target = unsafe { any_ref(self) };

        let settings = self.ivars().state.borrow().import_settings();
        let content = NSView::initWithFrame(
            NSView::alloc(mtm),
            NSRect::new(NSPoint::new(0.0, 0.0), FORMAT_SIZE),
        );

        let header = unsafe {
            NSButton::checkboxWithTitle_target_action(
                &NSString::from_str("Header row"),
                None,
                None,
                mtm,
            )
        };
        header.setFrame(NSRect::new(
            NSPoint::new(PANEL_INSET, 150.0),
            NSSize::new(120.0, 24.0),
        ));
        header.setState(if settings.first_row_is_header {
            NSControlStateValueOn
        } else {
            NSControlStateValueOff
        });
        content.addSubview(&header);

        content.addSubview(&secondary_label(
            "Skip rows",
            mtm,
            PANEL_INSET,
            122.0,
            110.0,
        ));
        let skip_rows = NSTextField::textFieldWithString(
            &NSString::from_str(&settings.skip_rows.to_string()),
            mtm,
        );
        skip_rows.setFrame(NSRect::new(
            NSPoint::new(128.0, 120.0),
            NSSize::new(92.0, 24.0),
        ));
        skip_rows.setPlaceholderString(Some(&NSString::from_str("0")));
        content.addSubview(&skip_rows);

        content.addSubview(&section_label("Separators", mtm, PANEL_INSET, 90.0));
        content.addSubview(&secondary_label(
            "CSV separator",
            mtm,
            PANEL_INSET,
            62.0,
            110.0,
        ));
        let delimiter = popup(
            &delimiter_titles(),
            delimiter_index(settings.delimiter),
            mtm,
            128.0,
            60.0,
            132.0,
        );
        unsafe {
            delimiter.setTarget(Some(target));
            delimiter.setAction(Some(sel!(formattingSeparatorChanged:)));
        }
        content.addSubview(&delimiter);

        let custom_delimiter = NSTextField::textFieldWithString(
            &NSString::from_str(&custom_delimiter_text(settings.delimiter)),
            mtm,
        );
        custom_delimiter.setFrame(NSRect::new(
            NSPoint::new(272.0, 60.0),
            NSSize::new(48.0, 24.0),
        ));
        custom_delimiter.setPlaceholderString(Some(&NSString::from_str("x")));
        custom_delimiter.setHidden(delimiter_index(settings.delimiter) != 5);
        content.addSubview(&custom_delimiter);

        let error_label = secondary_label(
            error,
            mtm,
            PANEL_INSET,
            38.0,
            FORMAT_SIZE.width - 2.0 * PANEL_INSET,
        );
        error_label.setTextColor(Some(&NSColor::systemRedColor()));
        content.addSubview(&error_label);

        let cancel = button(
            "Cancel",
            target,
            sel!(cancelFormatting:),
            mtm,
            186.0,
            12.0,
            76.0,
        );
        let done = button(
            "Done",
            target,
            sel!(doneFormatting:),
            mtm,
            270.0,
            12.0,
            72.0,
        );
        done.setKeyEquivalent(&NSString::from_str("\r"));
        cancel.setKeyEquivalent(&NSString::from_str("\u{1b}"));
        content.addSubview(&cancel);
        content.addSubview(&done);

        window.setContentView(Some(&content));
        FormattingPanel {
            header,
            skip_rows,
            delimiter,
            custom_delimiter,
            error_label,
        }
    }

    pub(crate) fn collect_formatting_draft(&self) -> Option<ImportSettings> {
        let panel_ref = self.ivars().formatting_panel.borrow();
        let panel = panel_ref.as_ref()?;

        let skip_rows = match panel
            .skip_rows
            .stringValue()
            .to_string()
            .trim()
            .parse::<usize>()
        {
            Ok(value) => value,
            Err(_) => {
                panel
                    .error_label
                    .setStringValue(&NSString::from_str("Skip rows must be a whole number."));
                return None;
            }
        };
        let delimiter = match delimiter_at(
            panel.delimiter.indexOfSelectedItem(),
            &panel.custom_delimiter.stringValue().to_string(),
        ) {
            Ok(value) => value,
            Err(err) => {
                panel.error_label.setStringValue(&NSString::from_str(&err));
                return None;
            }
        };
        Some(ImportSettings {
            first_row_is_header: panel.header.state() == NSControlStateValueOn,
            skip_rows,
            delimiter,
        })
    }

    pub(crate) fn update_custom_delimiter_visibility(&self) {
        if let Some(panel) = self.ivars().formatting_panel.borrow().as_ref() {
            panel
                .custom_delimiter
                .setHidden(panel.delimiter.indexOfSelectedItem() != 5);
        }
    }

    pub(crate) fn present_sort_filter_panel(&self) {
        if let Some(panel) = self.ivars().sort_filter_panel.borrow().as_ref() {
            panel.window.makeKeyAndOrderFront(None);
            return;
        }
        let mtm = self.mtm();
        let window = unsafe {
            NSWindow::initWithContentRect_styleMask_backing_defer(
                NSWindow::alloc(mtm),
                NSRect::new(
                    NSPoint::new(0.0, 0.0),
                    NSSize::new(SORT_FILTER_WIDTH, 200.0),
                ),
                NSWindowStyleMask::Titled,
                NSBackingStoreType::Buffered,
                false,
            )
        };
        unsafe { window.setReleasedWhenClosed(false) };
        window.setTitle(&NSString::from_str("Sort and Filter"));

        let (sorts, filters) = {
            let state = self.ivars().state.borrow();
            (state.sort_keys(), state.filter_rules())
        };
        let panel = self.build_sort_filter_panel(window.clone(), sorts, filters, "");
        self.ivars().sort_filter_panel.replace(Some(panel));

        window.center();
        window.makeKeyAndOrderFront(None);
    }

    pub(crate) fn rebuild_sort_filter_panel(
        &self,
        sort_rules: Vec<SortKey>,
        filter_rules: Vec<FilterRule>,
        error: &str,
    ) {
        let Some(window) = self
            .ivars()
            .sort_filter_panel
            .borrow()
            .as_ref()
            .map(|panel| panel.window.clone())
        else {
            return;
        };
        let panel = self.build_sort_filter_panel(window, sort_rules, filter_rules, error);
        self.ivars().sort_filter_panel.replace(Some(panel));
    }

    pub(crate) fn build_sort_filter_panel(
        &self,
        window: Retained<NSWindow>,
        sort_rules: Vec<SortKey>,
        filter_rules: Vec<FilterRule>,
        error: &str,
    ) -> SortFilterPanel {
        let mtm = self.mtm();
        let columns = self.column_titles();
        let body_height = 16.0
            + 2.0 * (RULE_HEIGHT + RULE_GAP)
            + rule_list_height(sort_rules.len())
            + rule_list_height(filter_rules.len())
            + 14.0
            + 4.0
            + if columns.is_empty() { 26.0 } else { 0.0 };
        let max_height = window.screen().map_or(600.0, |screen| {
            (screen.visibleFrame().size.height - 64.0).min(600.0)
        });
        let body_viewport = body_height.min(max_height - SORT_FILTER_FOOTER_HEIGHT);
        let size = NSSize::new(SORT_FILTER_WIDTH, body_viewport + SORT_FILTER_FOOTER_HEIGHT);
        window.setContentSize(size);

        let target = unsafe { any_ref(self) };
        let content = NSView::initWithFrame(NSView::alloc(mtm), NSRect::new(NSPoint::ZERO, size));
        let body = NSView::initWithFrame(
            NSView::alloc(mtm),
            NSRect::new(NSPoint::ZERO, NSSize::new(SORT_FILTER_WIDTH, body_height)),
        );
        let right = SORT_FILTER_WIDTH - PANEL_INSET;
        let mut y = body_height - 16.0 - RULE_HEIGHT;
        if columns.is_empty() {
            body.addSubview(&secondary_label(
                "Open a table with at least one column.",
                mtm,
                PANEL_INSET,
                y + 2.0,
                300.0,
            ));
            y -= 26.0;
        }
        body.addSubview(&section_label("Sorting", mtm, PANEL_INSET, y + 2.0));
        body.addSubview(&button(
            "+",
            target,
            sel!(addSortRule:),
            mtm,
            right - 130.0,
            y,
            28.0,
        ));
        body.addSubview(&button(
            "Reset sorting",
            target,
            sel!(resetSorting:),
            mtm,
            right - 96.0,
            y,
            96.0,
        ));

        let sort_top = y - RULE_GAP;
        let mut sort_rows = Vec::new();
        if sort_rules.is_empty() {
            body.addSubview(&secondary_label(
                "No sort rules",
                mtm,
                PANEL_INSET,
                sort_top - 20.0,
                220.0,
            ));
        }
        for (index, rule) in sort_rules.iter().enumerate() {
            let y = sort_top - RULE_HEIGHT - index as f64 * (RULE_HEIGHT + RULE_GAP);
            let column = popup(&columns, rule.column, mtm, PANEL_INSET, y, 248.0);
            let direction = popup(
                &["Ascending".to_string(), "Descending".to_string()],
                match rule.direction {
                    SortDirection::Ascending => 0,
                    SortDirection::Descending => 1,
                },
                mtm,
                278.0,
                y,
                130.0,
            );
            let delete = button(
                "Delete",
                target,
                sel!(deleteSortRule:),
                mtm,
                right - 72.0,
                y,
                72.0,
            );
            delete.setTag(index as NSInteger);
            body.addSubview(&column);
            body.addSubview(&direction);
            body.addSubview(&delete);
            sort_rows.push(SortRuleControls { column, direction });
        }

        y = sort_top - rule_list_height(sort_rules.len()) - 14.0 - RULE_HEIGHT;
        body.addSubview(&section_label("Filters", mtm, PANEL_INSET, y + 2.0));
        body.addSubview(&button(
            "+",
            target,
            sel!(addFilterRule:),
            mtm,
            right - 130.0,
            y,
            28.0,
        ));
        body.addSubview(&button(
            "Reset Filters",
            target,
            sel!(resetFilters:),
            mtm,
            right - 96.0,
            y,
            96.0,
        ));

        let filter_top = y - RULE_GAP;
        let mut filter_rows = Vec::new();
        if filter_rules.is_empty() {
            body.addSubview(&secondary_label(
                "No filter rules",
                mtm,
                PANEL_INSET,
                filter_top - 20.0,
                220.0,
            ));
        }
        for (index, rule) in filter_rules.iter().enumerate() {
            let y = filter_top - RULE_HEIGHT - index as f64 * (RULE_HEIGHT + RULE_GAP);
            let column = popup(&columns, rule.column, mtm, PANEL_INSET, y, 164.0);
            let operator = popup(
                &filter_operator_titles(),
                filter_operator_index(rule.operator),
                mtm,
                194.0,
                y,
                154.0,
            );
            let value = NSTextField::textFieldWithString(&NSString::from_str(&rule.value), mtm);
            value.setFrame(NSRect::new(
                NSPoint::new(360.0, y),
                NSSize::new(158.0, RULE_HEIGHT),
            ));
            value.setPlaceholderString(Some(&NSString::from_str("Value")));
            let delete = button(
                "Delete",
                target,
                sel!(deleteFilterRule:),
                mtm,
                right - 72.0,
                y,
                72.0,
            );
            delete.setTag(index as NSInteger);
            body.addSubview(&column);
            body.addSubview(&operator);
            body.addSubview(&value);
            body.addSubview(&delete);
            filter_rows.push(FilterRuleControls {
                column,
                operator,
                value,
            });
        }

        if body_height > body_viewport {
            let scroll = NSScrollView::initWithFrame(
                NSScrollView::alloc(mtm),
                NSRect::new(
                    NSPoint::new(0.0, SORT_FILTER_FOOTER_HEIGHT),
                    NSSize::new(SORT_FILTER_WIDTH, body_viewport),
                ),
            );
            scroll.setScrollerStyle(NSScrollerStyle::Overlay);
            scroll.setHasVerticalScroller(true);
            scroll.setDocumentView(Some(&body));
            content.addSubview(&scroll);
            body.scrollPoint(NSPoint::new(0.0, body_height - body_viewport));
        } else {
            body.setFrameOrigin(NSPoint::new(0.0, SORT_FILTER_FOOTER_HEIGHT));
            content.addSubview(&body);
        }

        let error_label = secondary_label(error, mtm, PANEL_INSET, 38.0, right - PANEL_INSET);
        error_label.setTextColor(Some(&NSColor::systemRedColor()));
        content.addSubview(&error_label);

        let cancel = button(
            "Cancel",
            target,
            sel!(cancelSortFilter:),
            mtm,
            right - 164.0,
            12.0,
            76.0,
        );
        let done = button(
            "Done",
            target,
            sel!(doneSortFilter:),
            mtm,
            right - 76.0,
            12.0,
            76.0,
        );
        done.setKeyEquivalent(&NSString::from_str("\r"));
        cancel.setKeyEquivalent(&NSString::from_str("\u{1b}"));
        content.addSubview(&cancel);
        content.addSubview(&done);

        window.setContentView(Some(&content));
        SortFilterPanel {
            window,
            sort_rows,
            filter_rows,
            error_label,
        }
    }

    pub(crate) fn collect_sort_filter_draft(&self) -> (Vec<SortKey>, Vec<FilterRule>) {
        let panel_ref = self.ivars().sort_filter_panel.borrow();
        let Some(panel) = panel_ref.as_ref() else {
            return (Vec::new(), Vec::new());
        };
        let sorts = panel
            .sort_rows
            .iter()
            .filter_map(|row| {
                let column = row.column.indexOfSelectedItem();
                if column < 0 {
                    return None;
                }
                Some(SortKey {
                    column: column as usize,
                    direction: if row.direction.indexOfSelectedItem() == 1 {
                        SortDirection::Descending
                    } else {
                        SortDirection::Ascending
                    },
                })
            })
            .collect::<Vec<_>>();

        let filters = panel
            .filter_rows
            .iter()
            .filter_map(|row| {
                let column = row.column.indexOfSelectedItem();
                if column < 0 {
                    return None;
                }
                let operator = filter_operator_at(row.operator.indexOfSelectedItem());
                let value = row.value.stringValue().to_string();
                if value.is_empty()
                    && !matches!(
                        operator,
                        FilterOperator::IsEmpty | FilterOperator::IsNotEmpty
                    )
                {
                    return None;
                }
                Some(FilterRule {
                    column: column as usize,
                    operator,
                    value,
                })
            })
            .collect::<Vec<_>>();
        (sorts, filters)
    }

    pub(crate) fn column_titles(&self) -> Vec<String> {
        let count = self
            .ivars()
            .state
            .borrow()
            .document
            .as_ref()
            .map(|doc| doc.column_count())
            .unwrap_or(0);
        (0..count)
            .map(|column| self.ivars().state.borrow().column_title(column))
            .collect()
    }
}

fn rule_list_height(count: usize) -> f64 {
    if count == 0 {
        20.0
    } else {
        count as f64 * (RULE_HEIGHT + RULE_GAP) - RULE_GAP
    }
}

pub(crate) fn delimiter_titles() -> Vec<String> {
    ["Comma", "Semicolon", "Tab", "Pipe", "Colon", "Custom"]
        .iter()
        .map(|title| title.to_string())
        .collect()
}

pub(crate) fn delimiter_index(delimiter: u8) -> usize {
    match delimiter {
        b',' => 0,
        b';' => 1,
        b'\t' => 2,
        b'|' => 3,
        b':' => 4,
        _ => 5,
    }
}

pub(crate) fn custom_delimiter_text(delimiter: u8) -> String {
    if delimiter_index(delimiter) == 5 {
        (delimiter as char).to_string()
    } else {
        String::new()
    }
}

pub(crate) fn delimiter_at(index: NSInteger, custom: &str) -> std::result::Result<u8, String> {
    match index {
        0 => Ok(b','),
        1 => Ok(b';'),
        2 => Ok(b'\t'),
        3 => Ok(b'|'),
        4 => Ok(b':'),
        _ => custom_delimiter(custom),
    }
}

pub(crate) fn custom_delimiter(value: &str) -> std::result::Result<u8, String> {
    let delimiter = if value == r"\t" {
        '\t'
    } else {
        single_character(value, "Custom separator")?
    };
    if delimiter == '\n' || delimiter == '\r' || delimiter == '"' {
        return Err("Custom separator cannot be a quote or line break.".to_string());
    }
    if !delimiter.is_ascii() {
        return Err("Custom separator must be one ASCII character.".to_string());
    }
    Ok(delimiter as u8)
}

pub(crate) fn single_character(value: &str, label: &str) -> std::result::Result<char, String> {
    let mut chars = value.chars();
    let Some(ch) = chars.next() else {
        return Err(format!("{label} must be one character."));
    };
    if chars.next().is_some() {
        return Err(format!("{label} must be one character."));
    }
    Ok(ch)
}

pub(crate) fn filter_operator_titles() -> Vec<String> {
    [
        "Contains",
        "Does not contain",
        "Equals",
        "Does not equal",
        "Starts with",
        "Ends with",
        "Greater than",
        "Greater than or equal",
        "Less than",
        "Less than or equal",
        "Is empty",
        "Is not empty",
    ]
    .iter()
    .map(|title| title.to_string())
    .collect()
}

pub(crate) fn filter_operator_index(operator: FilterOperator) -> usize {
    match operator {
        FilterOperator::Contains => 0,
        FilterOperator::DoesNotContain => 1,
        FilterOperator::Equals => 2,
        FilterOperator::DoesNotEqual => 3,
        FilterOperator::StartsWith => 4,
        FilterOperator::EndsWith => 5,
        FilterOperator::GreaterThan => 6,
        FilterOperator::GreaterThanOrEqual => 7,
        FilterOperator::LessThan => 8,
        FilterOperator::LessThanOrEqual => 9,
        FilterOperator::IsEmpty => 10,
        FilterOperator::IsNotEmpty => 11,
    }
}

pub(crate) fn filter_operator_at(index: NSInteger) -> FilterOperator {
    match index {
        1 => FilterOperator::DoesNotContain,
        2 => FilterOperator::Equals,
        3 => FilterOperator::DoesNotEqual,
        4 => FilterOperator::StartsWith,
        5 => FilterOperator::EndsWith,
        6 => FilterOperator::GreaterThan,
        7 => FilterOperator::GreaterThanOrEqual,
        8 => FilterOperator::LessThan,
        9 => FilterOperator::LessThanOrEqual,
        10 => FilterOperator::IsEmpty,
        11 => FilterOperator::IsNotEmpty,
        _ => FilterOperator::Contains,
    }
}
