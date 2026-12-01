//! Opt-in file drops on the existing clipboard data device. Unsubscribed
//! surfaces retain upstream behavior. No clipboard payload is exposed here.
use sctk::{
    data_device_manager::{ReadPipe, data_device::DataDeviceData, data_offer::DragOffer},
    reexports::client::{
        Proxy,
        protocol::{wl_data_device::WlDataDevice, wl_data_device_manager::DndAction},
    },
};
use std::{
    collections::HashMap,
    io,
    sync::{
        Arc, Mutex, OnceLock,
        mpsc::{self, Receiver, SyncSender},
    },
};

const MIME: &str = "text/uri-list";
#[derive(Clone)]
struct Subscriber {
    sender: SyncSender<io::Result<Transfer>>,
    hover: Arc<Mutex<Option<(f64, f64)>>>,
}
type Subscribers = HashMap<usize, Subscriber>;
fn subscribers() -> &'static Mutex<Subscribers> {
    static SUBSCRIBERS: OnceLock<Mutex<Subscribers>> = OnceLock::new();
    SUBSCRIBERS.get_or_init(Default::default)
}
/// A bounded receiver for one native surface. Keep it alive while the surface
/// exists and drop it before destroying that surface. The identifier is the
/// wl_surface proxy address; it is only compared, never dereferenced.
pub struct Subscription {
    surface: usize,
    receiver: Receiver<io::Result<Transfer>>,
    hover: Arc<Mutex<Option<(f64, f64)>>>,
}
impl Subscription {
    pub fn new(surface: usize) -> Self {
        let (sender, receiver) = mpsc::sync_channel(1);
        let hover = Arc::new(Mutex::new(None));
        subscribers().lock().unwrap().insert(
            surface,
            Subscriber {
                sender,
                hover: hover.clone(),
            },
        );
        Self {
            surface,
            receiver,
            hover,
        }
    }
    pub fn hover(&self) -> Option<(f64, f64)> {
        *self.hover.lock().unwrap()
    }
    pub fn try_recv(&self) -> Result<io::Result<Transfer>, mpsc::TryRecvError> {
        self.receiver.try_recv()
    }
}
impl Drop for Subscription {
    fn drop(&mut self) {
        subscribers().lock().unwrap().remove(&self.surface);
    }
}
/// One received URI list. Reading is the subscriber's responsibility; use
/// nonblocking reads with a byte limit and a deadline. Only Copy is negotiated.
pub struct Transfer {
    pub pipe: ReadPipe,
    pub position: (f64, f64),
    offer: DragOffer,
}
impl Transfer {
    /// Acknowledge successful reception, never a source-file move/delete.
    pub fn finish(&self) {
        if self.offer.inner().is_alive() && self.offer.selected_action == DndAction::Copy {
            self.offer.finish();
        }
    }
}
impl Drop for Transfer {
    fn drop(&mut self) {
        if self.offer.inner().is_alive() {
            self.offer.destroy();
        }
    }
}
fn offer(device: &WlDataDevice) -> Option<DragOffer> {
    device.data::<DataDeviceData>()?.drag_offer()
}
fn subscriber(offer: &DragOffer) -> Option<Subscriber> {
    subscribers()
        .lock()
        .unwrap()
        .get(&(offer.surface.id().as_ptr() as usize))
        .cloned()
}
pub(crate) fn enter(device: &WlDataDevice) -> Option<usize> {
    if let Some(offer) = offer(device) {
        if let Some(subscriber) = subscriber(&offer) {
            let accepts = offer.with_mime_types(|types| types.iter().any(|mime| mime == MIME));
            offer.accept_mime_type(offer.serial, accepts.then(|| MIME.to_owned()));
            offer.set_actions(DndAction::Copy, DndAction::Copy);
            if accepts {
                *subscriber.hover.lock().unwrap() = Some((offer.x, offer.y));
                return Some(offer.surface.id().as_ptr() as usize);
            }
        }
    }
    None
}
pub(crate) fn hover(surface: usize, position: Option<(f64, f64)>) {
    if let Some(subscriber) = subscribers().lock().unwrap().get(&surface) {
        *subscriber.hover.lock().unwrap() = position;
    }
}
pub(crate) fn receive(device: &WlDataDevice) {
    let Some(offer) = offer(device) else { return };
    let Some(sender) = subscriber(&offer) else {
        return;
    };
    if !offer.with_mime_types(|types| types.iter().any(|mime| mime == MIME)) {
        offer.destroy();
        return;
    }
    let received = offer.receive(MIME.into()).map(|pipe| Transfer {
        pipe,
        position: (offer.x, offer.y),
        offer: offer.clone(),
    });
    if received.is_err() {
        offer.destroy();
    }
    // A stalled UI cannot cause unbounded queues or block clipboard processing.
    let _ = sender.sender.try_send(received);
}
