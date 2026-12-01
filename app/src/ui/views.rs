use super::*;
use editable_csv_core::CsvDocument;
use objc2::ffi::NSInteger;
use objc2::rc::Retained;
use objc2::runtime::{ProtocolObject, Sel};
use objc2::{define_class, msg_send, sel, DefinedClass, MainThreadOnly};
use objc2_app_kit::{
    NSAutoresizingMaskOptions, NSBackingStoreType, NSBezelStyle, NSBorderType, NSBox, NSBoxType,
    NSButton, NSColor, NSEvent, NSFont, NSImage, NSMenu, NSPopUpButton, NSProgressIndicator,
    NSProgressIndicatorStyle, NSRectFill, NSScrollView, NSTableColumn, NSTableHeaderView,
    NSTableView, NSTableViewColumnAutoresizingStyle, NSTableViewGridLineStyle,
    NSTableViewSelectionHighlightStyle, NSTextAlignment, NSTextField, NSTextFieldCell, NSTextView,
    NSToolbar, NSToolbarDelegate, NSToolbarDisplayMode, NSToolbarFlexibleSpaceItemIdentifier,
    NSToolbarItem, NSWindow, NSWindowStyleMask, NSWindowToolbarStyle,
};
use objc2_foundation::{
    MainThreadMarker, NSArray, NSCopying, NSNotification, NSObject, NSObjectProtocol, NSPoint,
    NSRect, NSSize, NSString, NSUserDefaults,
};
use std::cell::OnceCell;

// Window chrome and the table view: constructing the AppKit view tree
// (toolbar, table, status bar, saving overlay), laying it out, building the
// columns, and styling cells.

const TOOLBAR_FORMAT: &str = "format";
const TOOLBAR_SORT_FILTER: &str = "sort-filter";
const TOOLBAR_FIND: &str = "find";
const TOOLBAR_UNDO: &str = "undo";
const TOOLBAR_REDO: &str = "redo";
const TOOLBAR_SAVE: &str = "save";

define_class!(
    // The window delegate retains the toolbar delegate and owns its target.
    #[unsafe(super = NSObject)]
    #[thread_kind = MainThreadOnly]
    #[ivars = *const Delegate]
    pub(crate) struct ToolbarDelegate;

    unsafe impl NSObjectProtocol for ToolbarDelegate {}

    unsafe impl NSToolbarDelegate for ToolbarDelegate {
        #[unsafe(method_id(toolbarDefaultItemIdentifiers:))]
        fn default_identifiers(&self, _toolbar: &NSToolbar) -> Retained<NSArray<NSString>> {
            toolbar_identifiers()
        }

        #[unsafe(method_id(toolbarAllowedItemIdentifiers:))]
        fn allowed_identifiers(&self, _toolbar: &NSToolbar) -> Retained<NSArray<NSString>> {
            toolbar_identifiers()
        }

        #[unsafe(method_id(toolbar:itemForItemIdentifier:willBeInsertedIntoToolbar:))]
        fn toolbar_item(
            &self,
            _toolbar: &NSToolbar,
            identifier: &NSString,
            _will_insert: bool,
        ) -> Option<Retained<NSToolbarItem>> {
            let configuration = match identifier.to_string().as_str() {
                TOOLBAR_FORMAT => Some(("Format", "tablecells", sel!(openFormatting:), 0)),
                TOOLBAR_SORT_FILTER => Some((
                    "Sort & Filter",
                    "line.3.horizontal.decrease.circle",
                    sel!(openSortFilter:),
                    0,
                )),
                TOOLBAR_FIND => Some(("Find", "magnifyingglass", sel!(openFind:), 1_000)),
                TOOLBAR_UNDO => Some((
                    "Undo",
                    "arrow.uturn.backward",
                    sel!(undoChange:),
                    0,
                )),
                TOOLBAR_REDO => Some((
                    "Redo",
                    "arrow.uturn.forward",
                    sel!(redoChange:),
                    0,
                )),
                TOOLBAR_SAVE => Some((
                    "Save",
                    "square.and.arrow.down",
                    sel!(saveDocument:),
                    1_000,
                )),
                _ => None,
            };
            configuration.map(|(label, symbol, action, priority)| {
                let item = NSToolbarItem::initWithItemIdentifier(
                    NSToolbarItem::alloc(self.mtm()),
                    identifier,
                );
                let label = NSString::from_str(label);
                item.setLabel(&label);
                item.setPaletteLabel(&label);
                item.setToolTip(Some(&label));
                if let Some(image) = NSImage::imageWithSystemSymbolName_accessibilityDescription(
                    &NSString::from_str(symbol),
                    Some(&label),
                ) {
                    image.setTemplate(true);
                    item.setImage(Some(&image));
                }
                item.setVisibilityPriority(priority);
                if let Some(owner) = unsafe { self.ivars().as_ref() } {
                    unsafe {
                        item.setTarget(Some(any_ref(owner)));
                        item.setAction(Some(action));
                    }
                }
                item
            })
        }
    }
);

fn toolbar_identifiers() -> Retained<NSArray<NSString>> {
    let items = [
        NSString::from_str(TOOLBAR_FORMAT),
        NSString::from_str(TOOLBAR_SORT_FILTER),
        NSString::from_str(TOOLBAR_FIND),
        NSString::from_str(TOOLBAR_UNDO),
        NSString::from_str(TOOLBAR_REDO),
        unsafe { NSToolbarFlexibleSpaceItemIdentifier }.copy(),
        NSString::from_str(TOOLBAR_SAVE),
    ];
    NSArray::from_retained_slice(&items)
}

#[derive(Default)]
pub(crate) struct TableIvars {
    owner: OnceCell<*const Delegate>,
    replacing_cell: std::cell::Cell<bool>,
}

define_class!(
    // SAFETY:
    // - NSTableView supports subclassing for event handling.
    // - Delegate owns the table, so the stored owner pointer is valid for the
    //   lifetime of the table.
    #[unsafe(super = NSTableView)]
    #[thread_kind = MainThreadOnly]
    #[ivars = TableIvars]
    pub(crate) struct EditableTableView;

    impl EditableTableView {
        #[unsafe(method(drawRect:))]
        fn draw_rect(&self, dirty_rect: NSRect) {
            unsafe {
                let _: () = msg_send![super(self), drawRect: dirty_rect];
            }
            self.draw_selection(dirty_rect);
        }

        #[unsafe(method(mouseDown:))]
        fn mouse_down(&self, event: &NSEvent) {
            if let Some(owner) = self.owner() {
                owner.table_mouse_down(self, event);
            }
        }

        #[unsafe(method(mouseDragged:))]
        fn mouse_dragged(&self, event: &NSEvent) {
            if let Some(owner) = self.owner() {
                owner.table_mouse_dragged(self, event);
            }
        }

        #[unsafe(method(mouseUp:))]
        fn mouse_up(&self, _event: &NSEvent) {
            if let Some(owner) = self.owner() {
                owner.table_mouse_up();
            }
        }

        #[unsafe(method(keyDown:))]
        fn key_down(&self, event: &NSEvent) {
            if self.owner().is_some_and(|owner| owner.table_key_down(event)) {
                return;
            }
            unsafe {
                let _: () = msg_send![super(self), keyDown: event];
            }
        }

        #[unsafe(method(textView:doCommandBySelector:))]
        fn editor_command(&self, editor: &NSTextView, command: Sel) -> bool {
            self.owner().is_some_and(|owner| {
                owner.table_editor_command(self, editor, command, self.ivars().replacing_cell.get())
            })
        }

        #[unsafe(method(textDidEndEditing:))]
        fn text_did_end_editing(&self, notification: &NSNotification) {
            self.ivars().replacing_cell.set(false);
            unsafe {
                let _: () = msg_send![super(self), textDidEndEditing: notification];
            }
        }

        #[unsafe(method_id(menuForEvent:))]
        fn menu_for_event(&self, event: &NSEvent) -> Option<Retained<NSMenu>> {
            self.owner()
                .and_then(|owner| owner.table_context_menu(self, event))
        }
    }
);

impl EditableTableView {
    pub(crate) fn set_replacing_cell(&self, replacing: bool) {
        self.ivars().replacing_cell.set(replacing);
    }

    fn draw_selection(&self, dirty_rect: NSRect) {
        let Some(owner) = self.owner() else {
            return;
        };
        let state = owner.ivars().state.borrow();
        let selection = &state.selection;
        let rows = self.rowsInRect(dirty_rect);
        let columns = self.columnIndexesInRect(dirty_rect);
        if columns.count() == 0 {
            return;
        }
        let row_end = self.numberOfRows() as usize;
        let column_end = self.numberOfColumns().saturating_sub(1) as usize;
        let first_column = columns.firstIndex().max(1);
        let last_column = columns.lastIndex().min(column_end);
        let active = selection.active_cell();
        let offset = state.header_row_count();

        user_accent_color().setFill();
        for row in rows.location..rows.location.saturating_add(rows.length).min(row_end) {
            for index in first_column..=last_column {
                let column = index - 1;
                let grid_row = row + offset;
                if !selection.contains_cell(grid_row, column) {
                    continue;
                }
                let outline_cell = grid_row == active.row && column == active.column;
                let frame = self.frameOfCellAtColumn_row(index as NSInteger, row as NSInteger);
                let NSRect { origin, size } = frame;
                let thickness = 2.0;
                if outline_cell || row == 0 || !selection.contains_cell(grid_row - 1, column) {
                    NSRectFill(NSRect::new(origin, NSSize::new(size.width, thickness)));
                }
                if outline_cell
                    || row + 1 == row_end
                    || !selection.contains_cell(grid_row + 1, column)
                {
                    NSRectFill(NSRect::new(
                        NSPoint::new(origin.x, origin.y + size.height - thickness),
                        NSSize::new(size.width, thickness),
                    ));
                }
                if outline_cell || column == 0 || !selection.contains_cell(grid_row, column - 1) {
                    NSRectFill(NSRect::new(origin, NSSize::new(thickness, size.height)));
                }
                if outline_cell
                    || column + 1 == column_end
                    || !selection.contains_cell(grid_row, column + 1)
                {
                    NSRectFill(NSRect::new(
                        NSPoint::new(origin.x + size.width - thickness, origin.y),
                        NSSize::new(thickness, size.height),
                    ));
                }
            }
        }
    }

    pub(crate) fn init_with_frame(mtm: MainThreadMarker, frame: NSRect) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(TableIvars::default());
        unsafe { msg_send![super(this), initWithFrame: frame] }
    }

    pub(crate) fn set_owner(&self, owner: &Delegate) {
        self.ivars().owner.set(owner as *const Delegate).ok();
    }

    pub(crate) fn owner(&self) -> Option<&Delegate> {
        self.ivars()
            .owner
            .get()
            .and_then(|owner| unsafe { owner.as_ref() })
    }
}

#[derive(Default)]
pub(crate) struct HeaderIvars {
    owner: OnceCell<*const Delegate>,
}

define_class!(
    #[unsafe(super = NSTableHeaderView)]
    #[thread_kind = MainThreadOnly]
    #[ivars = HeaderIvars]
    pub(crate) struct EditableHeaderView;

    impl EditableHeaderView {
        #[unsafe(method(drawRect:))]
        fn draw_rect(&self, dirty_rect: NSRect) {
            unsafe { let _: () = msg_send![super(self), drawRect: dirty_rect]; }
            self.draw_selection(dirty_rect);
        }

        #[unsafe(method(mouseDown:))]
        fn mouse_down(&self, event: &NSEvent) {
            if let Some(owner) = self.owner() {
                owner.finish_header_edit();
                if !event.modifierFlags().contains(objc2_app_kit::NSEventModifierFlags::Option) {
                    let point = self.convertPoint_fromView(event.locationInWindow(), None);
                    let column = self.columnAtPoint(point);
                    if column > 0 {
                        let frame = self.headerRectOfColumn(column);
                        let offset = point.x - frame.origin.x;
                        if offset > 4.0
                            && offset < frame.size.width - 4.0
                            && owner.ivars().state.borrow().editable_header(column as usize - 1).is_some()
                        {
                            if let Some(table) = owner.ivars().table.get() {
                                owner.table_mouse_down(table, event);
                                return;
                            }
                        }
                    }
                }
            }
            unsafe {
                let _: () = msg_send![super(self), mouseDown: event];
            }
        }

        #[unsafe(method(mouseDragged:))]
        fn mouse_dragged(&self, event: &NSEvent) {
            if let Some(owner) = self.owner() {
                if let Some(table) = owner.ivars().table.get() {
                    owner.table_mouse_dragged(table, event);
                }
            }
        }

        #[unsafe(method(mouseUp:))]
        fn mouse_up(&self, _event: &NSEvent) {
            if let Some(owner) = self.owner() {
                owner.table_mouse_up();
            }
        }

        #[unsafe(method_id(menuForEvent:))]
        fn menu_for_event(&self, event: &NSEvent) -> Option<Retained<NSMenu>> {
            let point = self.convertPoint_fromView(event.locationInWindow(), None);
            let column = self.columnAtPoint(point);
            self.owner().and_then(|owner| {
                (column > 0)
                    .then(|| column as usize - 1)
                    .and_then(|column| owner.header_context_menu(column))
            })
        }
    }
);

impl EditableHeaderView {
    fn draw_selection(&self, dirty_rect: NSRect) {
        let Some(owner) = self.owner() else {
            return;
        };
        let state = owner.ivars().state.borrow();
        if state.header_row_count() == 0 {
            return;
        }
        let active = state.selection.active_cell();
        let columns = state.grid_bounds().columns;
        user_accent_color().setFill();
        for column in 0..columns {
            let frame = self.headerRectOfColumn((column + 1) as NSInteger);
            if !objc2_foundation::NSIntersectsRect(frame, dirty_rect)
                || !state.selection.contains_cell(0, column)
            {
                continue;
            }
            let outline = active.row == 0 && active.column == column;
            let NSRect { origin, size } = frame;
            let thickness = 2.0;
            NSRectFill(NSRect::new(origin, NSSize::new(size.width, thickness)));
            NSRectFill(NSRect::new(
                NSPoint::new(origin.x, origin.y + size.height - thickness),
                NSSize::new(size.width, thickness),
            ));
            if outline || column == 0 || !state.selection.contains_cell(0, column - 1) {
                NSRectFill(NSRect::new(origin, NSSize::new(thickness, size.height)));
            }
            if outline || column + 1 == columns || !state.selection.contains_cell(0, column + 1) {
                NSRectFill(NSRect::new(
                    NSPoint::new(origin.x + size.width - thickness, origin.y),
                    NSSize::new(thickness, size.height),
                ));
            }
        }
    }

    fn init_with_frame(mtm: MainThreadMarker, frame: NSRect) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(HeaderIvars::default());
        unsafe { msg_send![super(this), initWithFrame: frame] }
    }

    fn set_owner(&self, owner: &Delegate) {
        self.ivars().owner.set(owner as *const Delegate).ok();
    }

    fn owner(&self) -> Option<&Delegate> {
        self.ivars()
            .owner
            .get()
            .and_then(|owner| unsafe { owner.as_ref() })
    }
}

impl Delegate {
    pub(crate) fn show_window(&self, mtm: MainThreadMarker) {
        if let Some(window) = self.ivars().window.get() {
            window.makeKeyAndOrderFront(None);
            return;
        }

        let window = unsafe {
            NSWindow::initWithContentRect_styleMask_backing_defer(
                NSWindow::alloc(mtm),
                NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(1120.0, 740.0)),
                NSWindowStyleMask::Titled
                    | NSWindowStyleMask::Closable
                    | NSWindowStyleMask::Miniaturizable
                    | NSWindowStyleMask::Resizable,
                NSBackingStoreType::Buffered,
                false,
            )
        };
        unsafe { window.setReleasedWhenClosed(false) };
        window.setRestorable(false);
        window.disableSnapshotRestoration();
        window.setTitle(&NSString::from_str(&self.ivars().state.borrow().title()));
        window.setContentMinSize(NSSize::new(520.0, 520.0));

        let content = window
            .contentView()
            .expect("window must have a content view");
        window.setToolbarStyle(NSWindowToolbarStyle::Unified);
        window.setToolbar(Some(&self.make_toolbar(mtm)));
        let status_bar = self.make_status_bar(mtm);
        let status_separator = self.make_status_separator(mtm);
        let status = self.make_status(mtm);
        let clear_filters = self.make_clear_filters(mtm);
        let selection_status = self.make_selection_status(mtm);
        let scroll = self.make_table_area(mtm);
        let saving_overlay = self.make_saving_overlay(mtm);
        content.addSubview(&scroll);
        content.addSubview(&status_bar);
        content.addSubview(&status_separator);
        content.addSubview(&status);
        content.addSubview(&clear_filters);
        content.addSubview(&selection_status);
        content.addSubview(&saving_overlay);

        window.center();
        window.setDelegate(Some(ProtocolObject::from_ref(self)));
        if let Some(table) = self.ivars().table.get() {
            window.setInitialFirstResponder(Some(table));
        }
        self.ivars().window.set(window.clone()).ok();
        self.layout_main_views();
        self.rebuild_columns();
        self.refresh_table();
        window.makeKeyAndOrderFront(None);
        if let Some(table) = self.ivars().table.get() {
            window.makeFirstResponder(Some(table));
        }
    }

    fn make_toolbar(&self, mtm: MainThreadMarker) -> Retained<NSToolbar> {
        let toolbar = NSToolbar::initWithIdentifier(
            NSToolbar::alloc(mtm),
            &NSString::from_str("Editable Document Toolbar"),
        );
        let delegate = ToolbarDelegate::alloc(mtm).set_ivars(self as *const Delegate);
        let delegate: Retained<ToolbarDelegate> = unsafe { msg_send![super(delegate), init] };
        toolbar.setDelegate(Some(ProtocolObject::from_ref(&*delegate)));
        toolbar.setDisplayMode(NSToolbarDisplayMode::IconAndLabel);
        self.ivars().toolbar_delegate.set(delegate).ok();
        self.ivars().toolbar.set(toolbar.clone()).ok();
        toolbar
    }

    pub(crate) fn toolbar_item_is_enabled(&self, item: &NSToolbarItem) -> bool {
        if self.is_saving() {
            return false;
        }
        let state = self.ivars().state.borrow();
        match item.itemIdentifier().to_string().as_str() {
            TOOLBAR_UNDO => state.can_undo(),
            TOOLBAR_REDO => state.can_redo(),
            _ => state.document.is_some(),
        }
    }

    pub(crate) fn make_status_bar(&self, mtm: MainThreadMarker) -> Retained<NSBox> {
        let bar = NSBox::initWithFrame(
            NSBox::alloc(mtm),
            NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(1120.0, STATUS_HEIGHT)),
        );
        bar.setBoxType(NSBoxType::Custom);
        bar.setTitle(&NSString::from_str(""));
        bar.setTransparent(false);
        bar.setBorderWidth(0.0);
        bar.setFillColor(&NSColor::windowBackgroundColor());
        bar.setAutoresizingMask(
            NSAutoresizingMaskOptions::ViewWidthSizable | NSAutoresizingMaskOptions::ViewMaxYMargin,
        );

        self.ivars().status_bar.set(bar.clone()).ok();
        bar
    }

    pub(crate) fn make_status_separator(&self, mtm: MainThreadMarker) -> Retained<NSBox> {
        let separator = NSBox::initWithFrame(
            NSBox::alloc(mtm),
            NSRect::new(
                NSPoint::new(0.0, STATUS_HEIGHT - STATUS_SEPARATOR_HEIGHT),
                NSSize::new(1120.0, STATUS_SEPARATOR_HEIGHT),
            ),
        );
        separator.setBoxType(NSBoxType::Custom);
        separator.setTitle(&NSString::from_str(""));
        separator.setTransparent(false);
        separator.setBorderWidth(0.0);
        separator.setFillColor(&NSColor::separatorColor().colorWithAlphaComponent(0.14));
        separator.setAutoresizingMask(
            NSAutoresizingMaskOptions::ViewWidthSizable | NSAutoresizingMaskOptions::ViewMaxYMargin,
        );
        self.ivars().status_separator.set(separator.clone()).ok();
        separator
    }

    pub(crate) fn make_status(&self, mtm: MainThreadMarker) -> Retained<NSTextField> {
        let status = NSTextField::labelWithString(&NSString::from_str(""), mtm);
        status.setFrame(NSRect::new(
            NSPoint::new(STATUS_SIDE_PADDING, status_label_y()),
            NSSize::new(1096.0, STATUS_LABEL_HEIGHT),
        ));
        status.setTextColor(Some(&NSColor::secondaryLabelColor()));
        status.setFont(Some(&NSFont::systemFontOfSize(12.0)));
        status.setAlignment(NSTextAlignment::Left);
        status.setAutoresizingMask(
            NSAutoresizingMaskOptions::ViewWidthSizable | NSAutoresizingMaskOptions::ViewMaxYMargin,
        );
        self.ivars().status.set(status.clone()).ok();
        status
    }

    pub(crate) fn make_clear_filters(&self, mtm: MainThreadMarker) -> Retained<NSButton> {
        let button = unsafe {
            NSButton::buttonWithTitle_target_action(
                &NSString::from_str("Clear Filters"),
                Some(any_ref(self)),
                Some(sel!(clearFilters:)),
                mtm,
            )
        };
        button.setBezelStyle(NSBezelStyle::AccessoryBarAction);
        button.setFont(Some(&NSFont::systemFontOfSize(12.0)));
        button.setToolTip(Some(&NSString::from_str(
            "Show all rows by removing every active filter",
        )));
        button.setHidden(true);
        self.ivars().clear_filters.set(button.clone()).ok();
        button
    }

    pub(crate) fn make_selection_status(&self, mtm: MainThreadMarker) -> Retained<NSPopUpButton> {
        let status = NSPopUpButton::initWithFrame_pullsDown(
            NSPopUpButton::alloc(mtm),
            NSRect::new(
                NSPoint::new(12.0, status_control_y()),
                NSSize::new(160.0, STATUS_CONTROL_HEIGHT),
            ),
            false,
        );
        status.setBezelStyle(NSBezelStyle::Toolbar);
        status.setFont(Some(&NSFont::systemFontOfSize(12.0)));
        status.setHidden(true);
        unsafe {
            status.setTarget(Some(any_ref(self)));
            status.setAction(Some(sel!(selectionMetricChanged:)));
        }
        status.setAutoresizingMask(
            NSAutoresizingMaskOptions::ViewMinXMargin | NSAutoresizingMaskOptions::ViewMaxYMargin,
        );
        self.ivars().selection_status.set(status.clone()).ok();
        status
    }

    pub(crate) fn make_table_area(&self, mtm: MainThreadMarker) -> Retained<NSScrollView> {
        let table = EditableTableView::init_with_frame(
            mtm,
            NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(1120.0, 672.0)),
        );
        table.set_owner(self);
        table.setBackgroundColor(&NSColor::textBackgroundColor());
        table.setGridColor(&NSColor::separatorColor());
        table.setUsesAlternatingRowBackgroundColors(true);
        table.setAllowsEmptySelection(true);
        table.setAllowsMultipleSelection(false);
        table.setAllowsColumnSelection(false);
        table.setAllowsColumnReordering(true);
        table.setAllowsColumnResizing(true);
        table.setSelectionHighlightStyle(NSTableViewSelectionHighlightStyle::None);
        table.setColumnAutoresizingStyle(NSTableViewColumnAutoresizingStyle::NoColumnAutoresizing);
        table.setGridStyleMask(
            NSTableViewGridLineStyle::SolidHorizontalGridLineMask
                | NSTableViewGridLineStyle::SolidVerticalGridLineMask,
        );
        table.setIntercellSpacing(NSSize::new(0.0, 0.0));
        table.setRowHeight(22.0);
        let header = EditableHeaderView::init_with_frame(
            mtm,
            NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(1120.0, 22.0)),
        );
        header.set_owner(self);
        table.setHeaderView(Some(&header));
        unsafe {
            table.setDataSource(Some(ProtocolObject::from_ref(self)));
            table.setDelegate(Some(ProtocolObject::from_ref(self)));
            table.setTarget(Some(any_ref(self)));
        }

        let scroll = NSScrollView::initWithFrame(
            NSScrollView::alloc(mtm),
            NSRect::new(
                NSPoint::new(0.0, STATUS_HEIGHT),
                NSSize::new(1120.0, 740.0 - STATUS_HEIGHT),
            ),
        );
        scroll.setAutoresizingMask(
            NSAutoresizingMaskOptions::ViewWidthSizable
                | NSAutoresizingMaskOptions::ViewHeightSizable,
        );
        scroll.setBorderType(NSBorderType::NoBorder);
        scroll.setBackgroundColor(&NSColor::textBackgroundColor());
        scroll.setHasVerticalScroller(true);
        scroll.setHasHorizontalScroller(true);
        scroll.setAutohidesScrollers(false);
        scroll.setDocumentView(Some(&table));

        self.ivars().table.set(table).ok();
        self.ivars().scroll.set(scroll.clone()).ok();
        scroll
    }

    pub(crate) fn make_saving_overlay(&self, mtm: MainThreadMarker) -> Retained<NSBox> {
        let overlay = NSBox::initWithFrame(
            NSBox::alloc(mtm),
            NSRect::new(NSPoint::new(0.0, STATUS_HEIGHT), NSSize::new(1120.0, 640.0)),
        );
        overlay.setBoxType(NSBoxType::Custom);
        overlay.setTitle(&NSString::from_str(""));
        overlay.setTransparent(false);
        overlay.setBorderWidth(0.0);
        overlay.setFillColor(&NSColor::windowBackgroundColor().colorWithAlphaComponent(0.82));
        overlay.setHidden(true);
        overlay.setAutoresizingMask(
            NSAutoresizingMaskOptions::ViewWidthSizable
                | NSAutoresizingMaskOptions::ViewHeightSizable,
        );

        let progress = NSProgressIndicator::initWithFrame(
            NSProgressIndicator::alloc(mtm),
            NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(32.0, 32.0)),
        );
        progress.setStyle(NSProgressIndicatorStyle::Spinning);
        progress.setIndeterminate(true);
        progress.setDisplayedWhenStopped(false);
        progress.sizeToFit();

        let label = NSTextField::labelWithString(&NSString::from_str("Saving..."), mtm);
        label.setFont(Some(&NSFont::systemFontOfSize(13.0)));
        label.setTextColor(Some(&NSColor::secondaryLabelColor()));
        label.setAlignment(NSTextAlignment::Center);

        overlay.addSubview(&progress);
        overlay.addSubview(&label);
        self.ivars().saving_progress.set(progress).ok();
        self.ivars().saving_label.set(label).ok();
        self.ivars().saving_overlay.set(overlay.clone()).ok();
        overlay
    }

    pub(crate) fn rebuild_columns(&self) {
        let Some(table) = self.ivars().table.get() else {
            return;
        };
        self.capture_column_widths();
        let mtm = self.mtm();
        let columns = table.tableColumns();
        for idx in (0..columns.count()).rev() {
            let column = columns.objectAtIndex(idx);
            table.removeTableColumn(&column);
        }

        let row_identifier = NSString::from_str(ROW_NUMBER_COLUMN);
        let row_column =
            NSTableColumn::initWithIdentifier(NSTableColumn::alloc(mtm), &row_identifier);
        row_column.setTitle(&NSString::from_str("#"));
        row_column.setWidth(54.0);
        row_column.setMinWidth(42.0);
        row_column.setEditable(false);
        table.addTableColumn(&row_column);

        let saved_widths = self.ivars().column_widths.borrow();
        let state = self.ivars().state.borrow();
        let Some(document) = state.document.as_ref() else {
            self.ivars().column_ids.borrow_mut().clear();
            return;
        };
        let count = state.grid_bounds().columns;
        let mut column_ids = Vec::with_capacity(count);
        for column in 0..count {
            let id = document.column_id(column);
            column_ids.extend(id);
            let identifier = NSString::from_str(&format!("c:{column}"));
            let table_column =
                NSTableColumn::initWithIdentifier(NSTableColumn::alloc(mtm), &identifier);
            let mut title = state
                .editable_header(column)
                .map_or_else(|| state.column_title(column), str::to_owned);
            if state.is_column_filtered(column) {
                title.push_str("  ▾");
            }
            table_column.setTitle(&NSString::from_str(&title));
            let width = id
                .and_then(|id| saved_widths.get(&id))
                .copied()
                .unwrap_or_else(|| suggested_column_width(document, column, &title));
            table_column.setWidth(width);
            table_column.setMinWidth(64.0);
            table_column.setMaxWidth(720.0);
            table_column.setEditable(true);
            table.addTableColumn(&table_column);
        }
        drop(state);
        drop(saved_widths);
        self.ivars().column_ids.replace(column_ids);
    }

    pub(crate) fn capture_column_widths(&self) {
        let Some(table) = self.ivars().table.get() else {
            return;
        };
        let ids = self.ivars().column_ids.borrow();
        let mut widths = self.ivars().column_widths.borrow_mut();
        let columns = table.tableColumns();
        for index in 1..columns.count() {
            let column = columns.objectAtIndex(index);
            let identifier = column.identifier().to_string();
            let visible = identifier
                .strip_prefix("c:")
                .and_then(|value| value.parse::<usize>().ok());
            if let Some(id) = visible.and_then(|visible| ids.get(visible)).copied() {
                widths.insert(id, column.width());
            }
        }
    }

    pub(crate) fn update_column_headers(&self) {
        let Some(table) = self.ivars().table.get() else {
            return;
        };
        let state = self.ivars().state.borrow();
        for (index, table_column) in table.tableColumns().iter().enumerate().skip(1) {
            let column = index - 1;
            let mut title = state
                .editable_header(column)
                .map_or_else(|| state.column_title(column), str::to_owned);
            if state.is_column_filtered(column) {
                title.push_str("  ▾");
            }
            table_column.setTitle(&NSString::from_str(&title));
        }
        if let Some(header) = table.headerView() {
            header.setNeedsDisplay(true);
        }
    }

    pub(crate) fn rebase_column_widths(&self) {
        self.capture_column_widths();
        self.ivars().column_ids.borrow_mut().clear();
    }

    pub(crate) fn refresh_table(&self) {
        self.refresh_find_matches();
        if let Some(table) = self.ivars().table.get() {
            table.reloadData();
        }
        self.update_status();
        self.restore_selection();
    }

    pub(crate) fn update_status(&self) {
        if let Some(status) = self.ivars().status.get() {
            status.setStringValue(&NSString::from_str(
                &self.ivars().state.borrow().status_text(),
            ));
        }
        if let Some(clear_filters) = self.ivars().clear_filters.get() {
            clear_filters.setHidden(self.ivars().state.borrow().active_filter_count() == 0);
        }
        if let Some(toolbar) = self.ivars().toolbar.get() {
            toolbar.validateVisibleItems();
        }
        self.update_selection_stats_button();
        self.layout_status_labels();
        if let Some(window) = self.ivars().window.get() {
            let state = self.ivars().state.borrow();
            window.setTitle(&NSString::from_str(&state.title()));
            window.setDocumentEdited(
                state
                    .document
                    .as_ref()
                    .is_some_and(editable_csv_core::CsvDocument::is_dirty),
            );
        }
    }

    pub(crate) fn update_selection_stats_button(&self) {
        let Some(selection_status) = self.ivars().selection_status.get() else {
            return;
        };
        let stats = self.ivars().state.borrow().selection_stats();
        selection_status.removeAllItems();
        if stats.is_empty() {
            selection_status.setHidden(true);
            return;
        }

        for stat in &stats {
            selection_status.addItemWithTitle(&NSString::from_str(&stat.display_text()));
        }

        let preferred = *self.ivars().selected_selection_metric.borrow();
        let selected_index = stats
            .iter()
            .position(|stat| stat.metric == preferred)
            .unwrap_or(0);
        self.ivars()
            .selected_selection_metric
            .replace(stats[selected_index].metric);
        selection_status.selectItemAtIndex(selected_index as NSInteger);
    }

    pub(crate) fn layout_main_views(&self) {
        let Some(window) = self.ivars().window.get() else {
            return;
        };
        let Some(content) = window.contentView() else {
            return;
        };
        let frame = content.frame();
        let width = frame.size.width.max(0.0);
        let height = frame.size.height.max(0.0);
        let find_height = self.find_bar_height();
        self.layout_find_bar(width, height);

        if let Some(scroll) = self.ivars().scroll.get() {
            scroll.setFrame(NSRect::new(
                NSPoint::new(0.0, STATUS_HEIGHT),
                NSSize::new(width, (height - STATUS_HEIGHT - find_height).max(0.0)),
            ));
        }

        if let Some(overlay) = self.ivars().saving_overlay.get() {
            let overlay_height = (height - STATUS_HEIGHT - find_height).max(0.0);
            overlay.setFrame(NSRect::new(
                NSPoint::new(0.0, STATUS_HEIGHT),
                NSSize::new(width, overlay_height),
            ));
            self.layout_saving_overlay(width, overlay_height);
        }

        if let Some(status_bar) = self.ivars().status_bar.get() {
            status_bar.setFrame(NSRect::new(
                NSPoint::new(0.0, 0.0),
                NSSize::new(width, STATUS_HEIGHT),
            ));
        }

        if let Some(separator) = self.ivars().status_separator.get() {
            separator.setFrame(NSRect::new(
                NSPoint::new(0.0, STATUS_HEIGHT - STATUS_SEPARATOR_HEIGHT),
                NSSize::new(width, STATUS_SEPARATOR_HEIGHT),
            ));
        }

        self.layout_status_labels();
    }

    pub(crate) fn layout_saving_overlay(&self, width: f64, height: f64) {
        let center_x = width / 2.0;
        let center_y = height / 2.0;
        if let Some(progress) = self.ivars().saving_progress.get() {
            let size = progress.frame().size;
            progress.setFrame(NSRect::new(
                NSPoint::new(center_x - size.width / 2.0, center_y + 8.0),
                size,
            ));
        }
        if let Some(label) = self.ivars().saving_label.get() {
            let label_width = 160.0_f64.min(width.max(0.0));
            label.setFrame(NSRect::new(
                NSPoint::new(center_x - label_width / 2.0, center_y - 26.0),
                NSSize::new(label_width, 20.0),
            ));
        }
    }

    pub(crate) fn layout_status_labels(&self) {
        let Some(status_bar) = self.ivars().status_bar.get() else {
            return;
        };
        let width = status_bar.frame().size.width.max(0.0);
        let available = (width - STATUS_SIDE_PADDING * 2.0).max(0.0);
        let stats_text = self
            .ivars()
            .selection_status
            .get()
            .and_then(|status| status.titleOfSelectedItem())
            .map(|title| title.to_string())
            .unwrap_or_default();
        let stats_width = if stats_text.is_empty() {
            0.0
        } else if available < 116.0 {
            available
        } else {
            estimated_status_text_width(&stats_text).clamp(116.0, available)
        };
        let clear_width = self
            .ivars()
            .clear_filters
            .get()
            .filter(|button| !button.isHidden())
            .map(|_| 88.0)
            .unwrap_or(0.0);

        if let Some(clear_filters) = self.ivars().clear_filters.get() {
            clear_filters.setFrame(NSRect::new(
                NSPoint::new(STATUS_SIDE_PADDING, status_control_y()),
                NSSize::new(clear_width, STATUS_CONTROL_HEIGHT),
            ));
        }

        if let Some(selection_status) = self.ivars().selection_status.get() {
            selection_status.setHidden(stats_text.is_empty());
            selection_status.setFrame(NSRect::new(
                NSPoint::new(
                    STATUS_SIDE_PADDING + available - stats_width,
                    status_control_y(),
                ),
                NSSize::new(stats_width, STATUS_CONTROL_HEIGHT),
            ));
        }

        if let Some(status) = self.ivars().status.get() {
            let left_origin = STATUS_SIDE_PADDING + clear_width;
            let clear_gap = if clear_width > 0.0 {
                STATUS_LABEL_GAP
            } else {
                0.0
            };
            let left_width = if stats_text.is_empty() {
                (available - clear_width - clear_gap).max(0.0)
            } else {
                (available - stats_width - STATUS_LABEL_GAP - clear_width - clear_gap).max(0.0)
            };
            status.setHidden(left_width < 32.0);
            status.setFrame(NSRect::new(
                NSPoint::new(left_origin + clear_gap, status_label_y()),
                NSSize::new(left_width, STATUS_LABEL_HEIGHT),
            ));
        }
    }

    pub(crate) fn restore_selection(&self) {
        let Some(table) = self.ivars().table.get() else {
            return;
        };
        unsafe { table.deselectAll(None) };
        let state = self.ivars().state.borrow();
        let active = state.selection.active_cell();
        if let Some(row) = active.row.checked_sub(state.header_row_count()) {
            if table.numberOfRows() > row as NSInteger {
                table.scrollRowToVisible(row as NSInteger);
            }
        }
        if let Some(header) = table.headerView() {
            header.setNeedsDisplay(true);
        }
        let visible_column = active.column + 1;
        if table.numberOfColumns() > visible_column as NSInteger {
            table.scrollColumnToVisible(visible_column as NSInteger);
        }
    }

    pub(crate) fn update_saving_ui(&self) {
        let saving = self.is_saving();
        if let Some(overlay) = self.ivars().saving_overlay.get() {
            overlay.setHidden(!saving);
        }
        if let Some(progress) = self.ivars().saving_progress.get() {
            unsafe {
                if saving {
                    progress.startAnimation(None);
                } else {
                    progress.stopAnimation(None);
                }
            }
        }
        if let Some(toolbar) = self.ivars().toolbar.get() {
            toolbar.validateVisibleItems();
        }
        if let Some(table) = self.ivars().table.get() {
            table.setAllowsColumnReordering(!saving);
        }
    }
}

pub(crate) fn apply_table_cell_style(
    cell: &NSTextFieldCell,
    visible_column: Option<VisibleColumn>,
    find_match: bool,
    find_active: bool,
) {
    cell.setFont(Some(&table_data_font()));

    if find_active {
        cell.setDrawsBackground(true);
        cell.setBackgroundColor(Some(&find_active_background()));
        cell.setTextColor(Some(&NSColor::labelColor()));
    } else if find_match {
        cell.setDrawsBackground(true);
        cell.setBackgroundColor(Some(&find_match_background()));
        cell.setTextColor(Some(&NSColor::labelColor()));
    } else if matches!(visible_column, Some(VisibleColumn::RowNumber)) {
        cell.setDrawsBackground(true);
        cell.setBackgroundColor(Some(&NSColor::quaternarySystemFillColor()));
        cell.setTextColor(Some(&NSColor::secondaryLabelColor()));
    } else {
        cell.setDrawsBackground(false);
        cell.setTextColor(Some(&NSColor::labelColor()));
    }
}

pub(crate) fn table_data_font() -> Retained<NSFont> {
    NSFont::userFixedPitchFontOfSize(13.0).unwrap_or_else(|| NSFont::systemFontOfSize(13.0))
}

pub(crate) fn find_match_background() -> Retained<NSColor> {
    NSColor::systemYellowColor().colorWithAlphaComponent(0.28)
}

pub(crate) fn find_active_background() -> Retained<NSColor> {
    NSColor::systemYellowColor().colorWithAlphaComponent(0.62)
}

pub(crate) fn user_accent_color() -> Retained<NSColor> {
    let defaults = NSUserDefaults::standardUserDefaults();
    let accent_key = NSString::from_str(APPLE_ACCENT_COLOR_KEY);
    match defaults.objectForKey(&accent_key) {
        None => NSColor::systemBlueColor(),
        Some(_) if defaults.integerForKey(&accent_key) == -1 => NSColor::systemBlueColor(),
        Some(_) => NSColor::controlAccentColor(),
    }
}

pub(crate) fn disable_window_restoration() {
    NSUserDefaults::standardUserDefaults()
        .setBool_forKey(false, &NSString::from_str("NSQuitAlwaysKeepsWindows"));
}

pub(crate) fn visible_column_from_table_column(
    table_column: &NSTableColumn,
) -> Option<VisibleColumn> {
    let identifier = table_column.identifier().to_string();
    if identifier == ROW_NUMBER_COLUMN {
        return Some(VisibleColumn::RowNumber);
    }
    identifier
        .strip_prefix("c:")
        .and_then(|value| value.parse::<usize>().ok())
        .map(VisibleColumn::Data)
}

pub(crate) fn estimated_status_text_width(text: &str) -> f64 {
    (text.chars().count() as f64 * 6.2 + 16.0).ceil()
}

fn suggested_column_width(document: &CsvDocument, column: usize, title: &str) -> f64 {
    let max_characters =
        (0..document.row_count().min(80)).fold(title.chars().count(), |max, row| {
            document
                .cell(row, column)
                .map(|value| max.max(value.chars().count()))
                .unwrap_or(max)
        });
    (max_characters as f64 * 7.8 + 30.0).clamp(88.0, 360.0)
}

pub(crate) fn status_label_y() -> f64 {
    (STATUS_HEIGHT - STATUS_LABEL_HEIGHT) / 2.0
}

pub(crate) fn status_control_y() -> f64 {
    (STATUS_HEIGHT - STATUS_CONTROL_HEIGHT) / 2.0
}
