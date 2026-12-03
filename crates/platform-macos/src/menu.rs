use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2::{DefinedClass, MainThreadOnly, define_class, msg_send, sel};
use objc2_app_kit::{
    NSControlStateValueOff, NSControlStateValueOn, NSImage, NSMenu, NSMenuItem, NSStatusBar,
    NSStatusItem, NSVariableStatusItemLength,
};
use objc2_foundation::{MainThreadMarker, NSObject, NSObjectProtocol, NSString};
use winit::event_loop::EventLoopProxy;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MenuEvent {
    Toggle,
    Wake,
    Quit,
}

define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = EventLoopProxy<MenuEvent>]
    struct MenuTarget;

    impl MenuTarget {
        #[unsafe(method(toggleSnow:))]
        fn toggle_snow(&self, _sender: Option<&AnyObject>) {
            let _ = self.ivars().send_event(MenuEvent::Toggle);
        }

        #[unsafe(method(quitApp:))]
        fn quit_app(&self, _sender: Option<&AnyObject>) {
            let _ = self.ivars().send_event(MenuEvent::Quit);
        }
    }
);

unsafe impl NSObjectProtocol for MenuTarget {}

impl MenuTarget {
    fn new(mtm: MainThreadMarker, proxy: EventLoopProxy<MenuEvent>) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(proxy);
        unsafe { msg_send![super(this), init] }
    }
}

pub struct StatusMenu {
    status_item: Retained<NSStatusItem>,
    toggle_item: Retained<NSMenuItem>,
    quit_item: Retained<NSMenuItem>,
    _menu: Retained<NSMenu>,
    _target: Retained<MenuTarget>,
}

impl StatusMenu {
    pub fn new(mtm: MainThreadMarker, enabled: bool, proxy: EventLoopProxy<MenuEvent>) -> Self {
        let target = MenuTarget::new(mtm, proxy);
        let status_item =
            NSStatusBar::systemStatusBar().statusItemWithLength(NSVariableStatusItemLength);

        if let Some(button) = status_item.button(mtm) {
            let icon = objc2::available!(macos = 11.0)
                .then(|| {
                    NSImage::imageWithSystemSymbolName_accessibilityDescription(
                        &NSString::from_str("snowflake"),
                        Some(&NSString::from_str("yuki")),
                    )
                })
                .flatten();
            if let Some(image) = icon {
                image.setTemplate(true);
                button.setImage(Some(&image));
            } else {
                button.setTitle(&NSString::from_str("*"));
            }
        }

        let menu = NSMenu::initWithTitle(NSMenu::alloc(mtm), &NSString::from_str("yuki"));
        let target_obj: &AnyObject = &target;

        let toggle_item = unsafe {
            let item = NSMenuItem::initWithTitle_action_keyEquivalent(
                NSMenuItem::alloc(mtm),
                &NSString::from_str("Snowfall"),
                Some(sel!(toggleSnow:)),
                &NSString::from_str(""),
            );
            item.setTarget(Some(target_obj));
            item
        };
        let quit_item = unsafe {
            let item = NSMenuItem::initWithTitle_action_keyEquivalent(
                NSMenuItem::alloc(mtm),
                &NSString::from_str("Quit yuki"),
                Some(sel!(quitApp:)),
                &NSString::from_str("q"),
            );
            item.setTarget(Some(target_obj));
            item
        };

        menu.addItem(&toggle_item);
        menu.addItem(&NSMenuItem::separatorItem(mtm));
        menu.addItem(&quit_item);
        status_item.setMenu(Some(&menu));

        let status = Self {
            status_item,
            toggle_item,
            quit_item,
            _menu: menu,
            _target: target,
        };
        status.set_enabled(enabled);
        status
    }

    pub fn set_enabled(&self, enabled: bool) {
        self.toggle_item.setState(if enabled {
            NSControlStateValueOn
        } else {
            NSControlStateValueOff
        });
    }
}

impl Drop for StatusMenu {
    fn drop(&mut self) {
        // Clear unretained menu item targets before dropping `_target`.
        unsafe {
            self.toggle_item.setTarget(None);
            self.quit_item.setTarget(None);
        }
        self.status_item.setMenu(None);
        NSStatusBar::systemStatusBar().removeStatusItem(&self.status_item);
    }
}
