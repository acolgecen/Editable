use super::*;
use objc2::runtime::AnyObject;
use objc2::{msg_send, sel, DefinedClass, MainThreadOnly};
use objc2_app_kit::{
    NSAlert, NSAlertFirstButtonReturn, NSAlertSecondButtonReturn, NSAlertStyle,
    NSAlertThirdButtonReturn, NSApplication, NSApplicationLaunchIsDefaultLaunchKey,
    NSEventModifierFlags, NSImage, NSImageNameApplicationIcon, NSMenu, NSModalResponseOK,
    NSOpenPanel, NSPopover, NSPopoverBehavior, NSSavePanel, NSTextField, NSView, NSViewController,
    NSWindow,
};
use objc2_foundation::{
    MainThreadMarker, NSArray, NSNotification, NSPoint, NSRect, NSRectEdge, NSSize, NSString,
    NSTimer,
};
use std::env;
use std::path::PathBuf;
use std::ptr;

// Modal flows and the main menu: opening and saving files, the welcome
// prompt, and the unsaved-changes confirmation.

impl Delegate {
    pub(crate) fn present_welcome_window(&self) {
        match choose_welcome_action(self.mtm()) {
            WelcomeChoice::New => {
                let result = self.ivars().state.borrow_mut().open_blank();
                if result.is_ok() {
                    self.show_window(self.mtm());
                }
                self.handle_result(result);
            }
            WelcomeChoice::Open => {
                if let Some(path) = choose_startup_file(self.mtm()) {
                    self.open_window_for_path(path);
                }
            }
            WelcomeChoice::Cancel => {}
            WelcomeChoice::Quit => {
                NSApplication::sharedApplication(self.mtm()).terminate(None);
            }
        }
    }

    pub(crate) fn open_window_for_path(&self, path: PathBuf) -> bool {
        let mtm = self.mtm();
        let delegate = Delegate::new(mtm);
        let result = delegate.ivars().state.borrow_mut().open_path(&path);
        if let Err(error) = result {
            let name = path
                .file_name()
                .unwrap_or(path.as_os_str())
                .to_string_lossy();
            self.show_file_error(&format!("Couldn't open “{name}”"), &error);
            return false;
        }
        delegate.show_window(mtm);
        self.ivars().window_delegates.borrow_mut().push(delegate);
        true
    }

    pub(crate) fn save_document_with_prompt(&self) -> bool {
        if self.is_saving() {
            return false;
        }
        self.dismiss_save_confirmation();
        self.finish_header_edit();
        if let Some(window) = self.ivars().window.get() {
            unsafe { window.endEditingFor(None) };
        }
        let target = {
            let state = self.ivars().state.borrow();
            let Some(doc) = state.document.as_ref() else {
                return true;
            };
            if doc.path().is_some() {
                None
            } else {
                Some(match choose_save_target(self.mtm(), &state.title()) {
                    Some(path) => path,
                    None => return false,
                })
            }
        };

        self.set_saving(true);
        let result = self.ivars().state.borrow_mut().save(target);
        let ok = result.is_ok();
        self.set_saving(false);
        if let Err(error) = &result {
            let name = self.ivars().state.borrow().title();
            self.show_file_error(&format!("Couldn't save “{name}”"), error);
        }
        self.handle_result(result);
        if ok {
            self.rebase_column_widths();
            self.rebuild_columns();
        }
        self.refresh_table();
        if ok {
            self.show_save_confirmation();
        }
        ok
    }

    fn show_save_confirmation(&self) {
        let Some(content) = self
            .ivars()
            .window
            .get()
            .and_then(|window| window.contentView())
        else {
            return;
        };
        let mtm = self.mtm();
        let label =
            NSTextField::labelWithString(&NSString::from_str("Changes saved to the file."), mtm);
        label.sizeToFit();
        label.setFrameOrigin(NSPoint::new(12.0, 8.0));
        let label_size = label.frame().size;
        let size = NSSize::new(label_size.width + 24.0, label_size.height + 16.0);
        let view = NSView::initWithFrame(NSView::alloc(mtm), NSRect::new(NSPoint::ZERO, size));
        view.addSubview(&label);

        let controller = NSViewController::new(mtm);
        controller.setView(&view);
        let popover = NSPopover::new(mtm);
        popover.setContentViewController(Some(&controller));
        popover.setContentSize(size);
        popover.setBehavior(NSPopoverBehavior::Semitransient);
        let bounds = content.bounds();
        let anchor = NSRect::new(
            NSPoint::new(
                bounds.origin.x + bounds.size.width - 56.0,
                bounds.size.height - 2.0,
            ),
            NSSize::new(40.0, 2.0),
        );
        popover.showRelativeToRect_ofView_preferredEdge(anchor, &content, NSRectEdge::MinY);
        let timer = unsafe {
            NSTimer::scheduledTimerWithTimeInterval_target_selector_userInfo_repeats(
                2.5,
                any_ref(self),
                sel!(dismissSaveConfirmation:),
                None,
                false,
            )
        };
        self.ivars()
            .save_confirmation
            .replace(Some((popover, timer)));
    }

    pub(crate) fn dismiss_save_confirmation(&self) {
        if let Some((popover, timer)) = self.ivars().save_confirmation.take() {
            timer.invalidate();
            popover.close();
        }
    }

    pub(crate) fn show_file_error(&self, message: &str, error: &editable_csv_core::CsvError) {
        let alert = NSAlert::new(self.mtm());
        alert.setAlertStyle(NSAlertStyle::Warning);
        alert.setMessageText(&NSString::from_str(message));
        alert.setInformativeText(&NSString::from_str(&error.to_string()));
        alert.addButtonWithTitle(&NSString::from_str("OK"));
        alert.runModal();
    }

    pub(crate) fn install_main_menu(&self, app: &NSApplication) {
        let mtm = self.mtm();
        let app_target = unsafe { any_ref(app) };
        let delegate_target = unsafe { any_ref(self) };
        let main_menu = NSMenu::initWithTitle(NSMenu::alloc(mtm), &NSString::from_str(""));

        let app_menu = NSMenu::initWithTitle(NSMenu::alloc(mtm), &NSString::from_str("Editable"));
        app_menu.addItem(&menu_item(
            "About Editable",
            app_target,
            Some(sel!(orderFrontStandardAboutPanel:)),
            "",
            NSEventModifierFlags::empty(),
            mtm,
        ));
        app_menu.addItem(&menu_item(
            "Check for Updates…",
            delegate_target,
            Some(sel!(checkForUpdates:)),
            "",
            NSEventModifierFlags::empty(),
            mtm,
        ));
        add_separator(&app_menu, mtm);
        app_menu.addItem(&menu_item(
            "Hide Editable",
            app_target,
            Some(sel!(hide:)),
            "h",
            NSEventModifierFlags::Command,
            mtm,
        ));
        app_menu.addItem(&menu_item(
            "Hide Others",
            app_target,
            Some(sel!(hideOtherApplications:)),
            "h",
            NSEventModifierFlags::Command | NSEventModifierFlags::Option,
            mtm,
        ));
        app_menu.addItem(&menu_item(
            "Show All",
            app_target,
            Some(sel!(unhideAllApplications:)),
            "",
            NSEventModifierFlags::empty(),
            mtm,
        ));
        add_separator(&app_menu, mtm);
        app_menu.addItem(&menu_item(
            "Quit Editable",
            app_target,
            Some(sel!(terminate:)),
            "q",
            NSEventModifierFlags::Command,
            mtm,
        ));
        add_submenu(&main_menu, "Editable", &app_menu, mtm);

        let file_menu = NSMenu::initWithTitle(NSMenu::alloc(mtm), &NSString::from_str("File"));
        file_menu.addItem(&menu_item(
            "Open...",
            delegate_target,
            Some(sel!(menuOpenDocument:)),
            "o",
            NSEventModifierFlags::Command,
            mtm,
        ));
        file_menu.addItem(&menu_item(
            "Save",
            delegate_target,
            Some(sel!(menuSaveDocument:)),
            "s",
            NSEventModifierFlags::Command,
            mtm,
        ));
        add_separator(&file_menu, mtm);
        file_menu.addItem(&menu_item(
            "Close Window",
            delegate_target,
            Some(sel!(menuCloseWindow:)),
            "w",
            NSEventModifierFlags::Command,
            mtm,
        ));
        add_submenu(&main_menu, "File", &file_menu, mtm);

        let edit_menu = NSMenu::initWithTitle(NSMenu::alloc(mtm), &NSString::from_str("Edit"));
        edit_menu.addItem(&menu_item(
            "Undo",
            delegate_target,
            Some(sel!(menuUndoChange:)),
            "z",
            NSEventModifierFlags::Command,
            mtm,
        ));
        edit_menu.addItem(&menu_item(
            "Redo",
            delegate_target,
            Some(sel!(menuRedoChange:)),
            "z",
            NSEventModifierFlags::Command | NSEventModifierFlags::Shift,
            mtm,
        ));
        add_separator(&edit_menu, mtm);
        edit_menu.addItem(&menu_item(
            "Edit Cell",
            delegate_target,
            Some(sel!(menuEditSelectedCell:)),
            "e",
            NSEventModifierFlags::Command,
            mtm,
        ));
        edit_menu.addItem(&menu_item(
            "Edit Header…",
            delegate_target,
            Some(sel!(menuEditHeader:)),
            "e",
            NSEventModifierFlags::Command | NSEventModifierFlags::Option,
            mtm,
        ));
        edit_menu.addItem(&menu_item(
            "Copy",
            delegate_target,
            Some(sel!(menuCopySelection:)),
            "c",
            NSEventModifierFlags::Command,
            mtm,
        ));
        edit_menu.addItem(&menu_item(
            "Paste",
            delegate_target,
            Some(sel!(menuPasteSelection:)),
            "v",
            NSEventModifierFlags::Command,
            mtm,
        ));
        edit_menu.addItem(&menu_item(
            "Select All",
            delegate_target,
            Some(sel!(menuSelectAll:)),
            "a",
            NSEventModifierFlags::Command,
            mtm,
        ));
        add_separator(&edit_menu, mtm);
        edit_menu.addItem(&menu_item(
            "Find",
            delegate_target,
            Some(sel!(menuFind:)),
            "f",
            NSEventModifierFlags::Command,
            mtm,
        ));
        edit_menu.addItem(&menu_item(
            "Find Next",
            delegate_target,
            Some(sel!(menuFindNext:)),
            "g",
            NSEventModifierFlags::Command,
            mtm,
        ));
        edit_menu.addItem(&menu_item(
            "Find Previous",
            delegate_target,
            Some(sel!(menuFindPrevious:)),
            "g",
            NSEventModifierFlags::Command | NSEventModifierFlags::Shift,
            mtm,
        ));
        edit_menu.addItem(&menu_item(
            "Delete Selection",
            delegate_target,
            Some(sel!(menuDeleteSelection:)),
            "",
            NSEventModifierFlags::empty(),
            mtm,
        ));
        add_submenu(&main_menu, "Edit", &edit_menu, mtm);

        let table_menu = NSMenu::initWithTitle(NSMenu::alloc(mtm), &NSString::from_str("Table"));
        table_menu.addItem(&menu_item(
            "Formatting...",
            delegate_target,
            Some(sel!(menuOpenFormatting:)),
            "",
            NSEventModifierFlags::empty(),
            mtm,
        ));
        table_menu.addItem(&menu_item(
            "Sort and Filter...",
            delegate_target,
            Some(sel!(menuOpenSortFilter:)),
            "f",
            NSEventModifierFlags::Command | NSEventModifierFlags::Option,
            mtm,
        ));
        table_menu.addItem(&menu_item(
            "Sort Ascending",
            delegate_target,
            Some(sel!(menuSortAscending:)),
            "",
            NSEventModifierFlags::empty(),
            mtm,
        ));
        table_menu.addItem(&menu_item(
            "Sort Descending",
            delegate_target,
            Some(sel!(menuSortDescending:)),
            "",
            NSEventModifierFlags::empty(),
            mtm,
        ));
        add_separator(&table_menu, mtm);
        table_menu.addItem(&menu_item(
            "Add Row",
            delegate_target,
            Some(sel!(menuAddRow:)),
            "",
            NSEventModifierFlags::empty(),
            mtm,
        ));
        table_menu.addItem(&menu_item(
            "Add Column",
            delegate_target,
            Some(sel!(menuAddColumn:)),
            "",
            NSEventModifierFlags::empty(),
            mtm,
        ));
        table_menu.addItem(&menu_item(
            "Move Row Up",
            delegate_target,
            Some(sel!(menuMoveRowUp:)),
            "",
            NSEventModifierFlags::empty(),
            mtm,
        ));
        table_menu.addItem(&menu_item(
            "Move Row Down",
            delegate_target,
            Some(sel!(menuMoveRowDown:)),
            "",
            NSEventModifierFlags::empty(),
            mtm,
        ));
        table_menu.addItem(&menu_item(
            "Move Column Left",
            delegate_target,
            Some(sel!(menuMoveColumnLeft:)),
            "",
            NSEventModifierFlags::empty(),
            mtm,
        ));
        table_menu.addItem(&menu_item(
            "Move Column Right",
            delegate_target,
            Some(sel!(menuMoveColumnRight:)),
            "",
            NSEventModifierFlags::empty(),
            mtm,
        ));
        add_submenu(&main_menu, "Table", &table_menu, mtm);

        let window_menu = NSMenu::initWithTitle(NSMenu::alloc(mtm), &NSString::from_str("Window"));
        window_menu.addItem(&menu_item(
            "Minimize",
            delegate_target,
            Some(sel!(menuMinimizeWindow:)),
            "m",
            NSEventModifierFlags::Command,
            mtm,
        ));
        window_menu.addItem(&menu_item(
            "Bring All to Front",
            app_target,
            Some(sel!(arrangeInFront:)),
            "",
            NSEventModifierFlags::empty(),
            mtm,
        ));
        add_submenu(&main_menu, "Window", &window_menu, mtm);

        app.setWindowsMenu(Some(&window_menu));
        app.setMainMenu(Some(&main_menu));
    }

    pub(crate) fn confirm_close_with_unsaved_changes(&self) -> CloseChoice {
        let filename = self.ivars().state.borrow().title();
        let alert = NSAlert::new(self.mtm());
        alert.setAlertStyle(NSAlertStyle::Warning);
        alert.setMessageText(&NSString::from_str(&format!(
            "Do you want to save the changes made to \"{filename}\"?"
        )));
        alert.setInformativeText(&NSString::from_str(
            "Your changes will be lost if you don't save them.",
        ));
        alert.addButtonWithTitle(&NSString::from_str("Save"));
        alert.addButtonWithTitle(&NSString::from_str("Don't Save"));
        alert.addButtonWithTitle(&NSString::from_str("Cancel"));

        match alert.runModal() {
            response if response == NSAlertFirstButtonReturn => CloseChoice::Save,
            response if response == NSAlertSecondButtonReturn => CloseChoice::Discard,
            response if response == NSAlertThirdButtonReturn => CloseChoice::Cancel,
            _ => CloseChoice::Cancel,
        }
    }
}

pub(crate) fn launch_is_default_launch(notification: &NSNotification) -> bool {
    let Some(user_info) = notification.userInfo() else {
        return true;
    };
    let user_info = unsafe { user_info.cast_unchecked::<NSString, AnyObject>() };
    let launch_key = unsafe { NSApplicationLaunchIsDefaultLaunchKey };
    let Some(value) = user_info.objectForKey(launch_key) else {
        return true;
    };
    unsafe { msg_send![&*value, boolValue] }
}

pub(crate) fn launch_path_arg() -> Option<PathBuf> {
    env::args_os().skip(1).find_map(|arg| {
        let value = arg.to_string_lossy();
        if value.starts_with("-psn_") {
            None
        } else {
            Some(PathBuf::from(arg))
        }
    })
}

#[allow(deprecated)] // setAllowedFileTypes: is deprecated in favour of setAllowedContentTypes:
pub(crate) fn choose_startup_file(mtm: MainThreadMarker) -> Option<PathBuf> {
    let panel = NSOpenPanel::openPanel(mtm);
    panel.setCanChooseFiles(true);
    panel.setCanChooseDirectories(false);
    panel.setAllowsMultipleSelection(false);
    panel.setResolvesAliases(true);
    panel.setTitle(Some(&NSString::from_str("Open CSV File")));
    panel.setMessage(Some(&NSString::from_str(
        "Choose a CSV file to open in Editable.",
    )));
    panel.setPrompt(Some(&NSString::from_str("Open")));
    panel.setAllowedFileTypes(Some(&NSArray::from_retained_slice(&[NSString::from_str(
        "csv",
    )])));

    if panel.runModal() == NSModalResponseOK {
        panel.URL().and_then(|url| url.to_file_path())
    } else {
        None
    }
}

pub(crate) fn choose_welcome_action(mtm: MainThreadMarker) -> WelcomeChoice {
    let alert = NSAlert::new(mtm);
    alert.setAlertStyle(NSAlertStyle::Informational);
    alert.setMessageText(&NSString::from_str("Welcome to Editable"));
    alert.setInformativeText(&NSString::from_str(
        "Create a fresh CSV file or open an existing one.",
    ));
    let application_icon = unsafe { NSImageNameApplicationIcon };
    if let Some(icon) = NSImage::imageNamed(application_icon) {
        unsafe { alert.setIcon(Some(&icon)) };
    }
    alert.addButtonWithTitle(&NSString::from_str("Create New File"));
    alert.addButtonWithTitle(&NSString::from_str("Open Existing File"));
    alert.addButtonWithTitle(&NSString::from_str("Cancel"));
    alert.addButtonWithTitle(&NSString::from_str("Quit Editable"));
    let buttons = alert.buttons();
    if buttons.count() >= 3 {
        let cancel_button = buttons.objectAtIndex(2);
        cancel_button.setKeyEquivalent(&NSString::from_str("\u{1b}"));
        cancel_button.setKeyEquivalentModifierMask(NSEventModifierFlags::empty());
    }
    if buttons.count() >= 4 {
        // A visible Quit button that also responds to Cmd+Q while the modal runs;
        // a hidden button does not handle its key equivalent.
        let quit_button = buttons.objectAtIndex(3);
        quit_button.setKeyEquivalent(&NSString::from_str("q"));
        quit_button.setKeyEquivalentModifierMask(NSEventModifierFlags::Command);
    }

    match alert.runModal() {
        response if response == NSAlertFirstButtonReturn => WelcomeChoice::New,
        response if response == NSAlertSecondButtonReturn => WelcomeChoice::Open,
        response if response == NSAlertThirdButtonReturn => WelcomeChoice::Cancel,
        _ => WelcomeChoice::Quit,
    }
}

pub(crate) fn choose_save_target(mtm: MainThreadMarker, filename: &str) -> Option<PathBuf> {
    let panel = NSSavePanel::savePanel(mtm);
    panel.setCanCreateDirectories(true);
    panel.setTitle(Some(&NSString::from_str("Save CSV")));
    panel.setMessage(Some(&NSString::from_str(
        "Choose where to save this CSV file.",
    )));
    panel.setPrompt(Some(&NSString::from_str("Save")));
    panel.setNameFieldStringValue(&NSString::from_str(filename));

    if panel.runModal() == NSModalResponseOK {
        panel.URL().and_then(|url| url.to_file_path())
    } else {
        None
    }
}

pub(crate) fn window_delegate_matches(delegate: &Delegate, target: &NSWindow) -> bool {
    let Some(window) = delegate.ivars().window.get() else {
        return false;
    };
    let window: &NSWindow = window;
    ptr::eq(window, target)
}

pub(crate) fn window_delegate_is_visible(delegate: &Delegate) -> bool {
    delegate
        .ivars()
        .window
        .get()
        .is_some_and(|window| window.isVisible())
}
