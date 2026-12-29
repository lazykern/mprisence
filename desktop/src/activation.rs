use raw_window_handle::{RawDisplayHandle, RawWindowHandle};
use wayland_client::backend::{Backend, ObjectId};
use wayland_client::globals::{registry_queue_init, GlobalListContents};
use wayland_client::protocol::{wl_registry, wl_surface::WlSurface};
use wayland_client::{Connection, Dispatch, Proxy, QueueHandle};
use wayland_protocols::xdg::activation::v1::client::xdg_activation_v1::{self, XdgActivationV1};

struct State;

impl Dispatch<wl_registry::WlRegistry, GlobalListContents> for State {
    fn event(
        _: &mut Self,
        _: &wl_registry::WlRegistry,
        _: wl_registry::Event,
        _: &GlobalListContents,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<XdgActivationV1, ()> for State {
    fn event(
        _: &mut Self,
        _: &XdgActivationV1,
        _: xdg_activation_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

pub struct Raiser {
    conn: Connection,
    activation: XdgActivationV1,
    surface: WlSurface,
}

impl Raiser {
    /// # Safety
    /// Both handles must stay valid for as long as the `Raiser` lives.
    pub unsafe fn new(display: RawDisplayHandle, window: RawWindowHandle) -> Option<Self> {
        let (RawDisplayHandle::Wayland(display), RawWindowHandle::Wayland(window)) =
            (display, window)
        else {
            return None;
        };
        let backend = Backend::from_foreign_display(display.display.as_ptr().cast());
        let conn = Connection::from_backend(backend);
        let (globals, queue) = registry_queue_init::<State>(&conn).ok()?;
        let activation = globals.bind(&queue.handle(), 1..=1, ()).ok()?;
        let id = ObjectId::from_ptr(WlSurface::interface(), window.surface.as_ptr().cast()).ok()?;
        let surface = WlSurface::from_id(&conn, id).ok()?;
        Some(Self {
            conn,
            activation,
            surface,
        })
    }

    pub fn raise(&self, token: &str) {
        self.activation.activate(token.to_owned(), &self.surface);
        let _ = self.conn.flush();
    }
}
