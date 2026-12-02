use smithay_client_toolkit::{
    reexports::client::{
        Connection, Proxy, QueueHandle,
        protocol::{wl_pointer::WlPointer, wl_seat::WlSeat},
    },
    seat::{
        Capability, SeatHandler, SeatState,
        pointer::{
            CursorIcon, PointerData, PointerEvent, PointerEventKind, PointerHandler, ThemeSpec,
        },
    },
};

use crate::{Shm, ShmHandler, SnowPointer, WaylandHost};

impl ShmHandler for WaylandHost {
    fn shm_state(&mut self) -> &mut Shm {
        self.shm.as_mut().unwrap()
    }
}

impl SeatHandler for WaylandHost {
    fn seat_state(&mut self) -> &mut SeatState {
        &mut self.seats
    }

    fn new_seat(&mut self, _: &Connection, _: &QueueHandle<Self>, _: WlSeat) {}

    fn new_capability(
        &mut self,
        _: &Connection,
        qh: &QueueHandle<Self>,
        seat: WlSeat,
        capability: Capability,
    ) {
        if self.mouse_snowballs
            && capability == Capability::Pointer
            && self.pointer.is_none()
            && let Some(shm) = &self.shm
        {
            let surface = self.compositor.create_surface(qh);
            self.pointer = self
                .seats
                .get_pointer_with_theme::<Self, ()>(
                    qh,
                    &seat,
                    shm.wl_shm(),
                    surface.clone(),
                    ThemeSpec::default(),
                )
                .ok();
            if self.pointer.is_none() {
                surface.destroy();
            }
        }
    }

    fn remove_capability(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        seat: WlSeat,
        capability: Capability,
    ) {
        if capability == Capability::Pointer
            && self.pointer.as_ref().is_some_and(|pointer| {
                pointer
                    .pointer()
                    .data::<PointerData<()>>()
                    .is_some_and(|data| data.seat() == &seat)
            })
        {
            self.remove_pointer();
        }
    }

    fn remove_seat(&mut self, conn: &Connection, qh: &QueueHandle<Self>, seat: WlSeat) {
        self.remove_capability(conn, qh, seat, Capability::Pointer);
    }
}

impl WaylandHost {
    fn remove_pointer(&mut self) {
        self.pointer = None;
        for overlay in &mut self.overlays {
            overlay.snow.pointer(SnowPointer::Cancel, [0.0; 2], 0);
        }
    }
}

impl PointerHandler for WaylandHost {
    fn pointer_frame(
        &mut self,
        conn: &Connection,
        _: &QueueHandle<Self>,
        _: &WlPointer,
        events: &[PointerEvent],
    ) {
        for event in events {
            if let Some(pointer) = &self.pointer {
                let icon = match event.kind {
                    PointerEventKind::Enter { .. }
                    | PointerEventKind::Release { button: 272, .. } => Some(CursorIcon::Grab),
                    PointerEventKind::Press { button: 272, .. } => Some(CursorIcon::Grabbing),
                    _ => None,
                };
                if let Some(icon) = icon {
                    let _ = pointer.set_cursor(conn, icon);
                }
            }
            let (action, time) = match event.kind {
                PointerEventKind::Press {
                    button: 272, time, ..
                } => {
                    self.last_pointer_time = time;
                    (SnowPointer::Press, time)
                }
                PointerEventKind::Motion { time } => {
                    self.last_pointer_time = time;
                    (SnowPointer::Move, time)
                }
                PointerEventKind::Release {
                    button: 272, time, ..
                } => {
                    self.last_pointer_time = time;
                    (SnowPointer::Release, time)
                }
                // Keep the throw velocity if focus leaves mid-swing instead of dropping dead.
                PointerEventKind::Leave { .. } => (SnowPointer::Release, self.last_pointer_time),
                _ => continue,
            };
            if let Some(overlay) = Self::find_overlay(&mut self.overlays, &event.surface) {
                overlay.snow.pointer(
                    action,
                    [event.position.0 as f32, event.position.1 as f32],
                    time,
                );
                if !matches!(action, SnowPointer::Move)
                    && let Some(layer) = overlay.layer.as_mut()
                {
                    let _ = layer.update_input(&self.compositor, &*overlay.snow);
                    let _ = conn.flush();
                }
            }
        }
    }
}
