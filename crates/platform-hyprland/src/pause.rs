use smithay_client_toolkit::reexports::{
    client::{
        Connection, Dispatch, QueueHandle, delegate_noop, globals::GlobalList,
        protocol::wl_seat::WlSeat,
    },
    protocols::ext::idle_notify::v1::client::{
        ext_idle_notification_v1::{self, ExtIdleNotificationV1},
        ext_idle_notifier_v1::ExtIdleNotifierV1,
    },
};
use wayland_protocols_hyprland::lock_notify::v1::client::{
    hyprland_lock_notification_v1::{self, HyprlandLockNotificationV1},
    hyprland_lock_notifier_v1::HyprlandLockNotifierV1,
};

use crate::WaylandHost;

pub(crate) fn subscribe(globals: &GlobalList, qh: &QueueHandle<WaylandHost>) -> bool {
    if let Ok(notifier) = globals.bind::<HyprlandLockNotifierV1, _, _>(qh, 1..=1, ()) {
        notifier.get_lock_notification(qh, ());
        notifier.destroy();
    }
    let (Ok(seat), Ok(notifier)) = (
        globals.bind::<WlSeat, _, _>(qh, 1..=1, ()),
        globals.bind::<ExtIdleNotifierV1, _, _>(qh, 1..=1, ()),
    ) else {
        return false;
    };
    // On Hyprlan a zero timeout reports idle immediately unless inhibited.
    notifier.get_idle_notification(0, &seat, qh, ());
    notifier.destroy();
    true
}

impl Dispatch<HyprlandLockNotificationV1, ()> for WaylandHost {
    fn event(
        state: &mut Self,
        _: &HyprlandLockNotificationV1,
        event: hyprland_lock_notification_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            hyprland_lock_notification_v1::Event::Locked => state.locked = true,
            hyprland_lock_notification_v1::Event::Unlocked => state.locked = false,
            _ => {}
        }
    }
}

impl Dispatch<ExtIdleNotificationV1, ()> for WaylandHost {
    fn event(
        state: &mut Self,
        _: &ExtIdleNotificationV1,
        event: ext_idle_notification_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            ext_idle_notification_v1::Event::Idled => state.idle_inhibited = false,
            ext_idle_notification_v1::Event::Resumed => state.idle_inhibited = true,
            _ => {}
        }
    }
}

delegate_noop!(WaylandHost: ignore WlSeat);
delegate_noop!(WaylandHost: ignore ExtIdleNotifierV1);
delegate_noop!(WaylandHost: ignore HyprlandLockNotifierV1);
