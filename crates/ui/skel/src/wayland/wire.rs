//! What a window's commits are sent with: the globals their requests use and the queues their objects go on. A
//! reconnect makes a new one (`reconnect.rs`).

use crate::wayland::MainState;
use crate::wayland::reader::ReaderState;
use wayland_client::QueueHandle;
use wayland_client::protocol::wl_compositor::WlCompositor;
use wayland_client::protocol::wl_shm::WlShm;
use wayland_protocols::wp::presentation_time::client::wp_presentation::WpPresentation;

pub(crate) struct Wire {
    pub(crate) compositor: Option<WlCompositor>,
    pub(crate) presentation: Option<WpPresentation>,
    pub(crate) shm: Option<WlShm>,
    pub(crate) mqh: QueueHandle<MainState>,
    pub(crate) rqh: QueueHandle<ReaderState>,
}
