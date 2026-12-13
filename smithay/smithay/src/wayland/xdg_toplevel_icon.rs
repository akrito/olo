//! XDG Toplevel Icon
//!
//! This protocol allows clients to set icons for their toplevel surfaces either via the XDG icon stock (using an icon name), or from pixel data.
//!
//! In order to advertise toplevel icon global call [XdgToplevelIconManager::new].
//! Currently attached icon is available in double-buffered [ToplevelIconCachedState]
//!
//! ```
//! use smithay::wayland::xdg_toplevel_icon::{XdgToplevelIconManager, XdgToplevelIconHandler};
//! use wayland_protocols::xdg::shell::server::xdg_toplevel::XdgToplevel;
//! use wayland_server::protocol::wl_surface::WlSurface;
//!
//! # struct State;
//! # let mut display = wayland_server::Display::<State>::new().unwrap();
//!
//! XdgToplevelIconManager::new::<State>(
//!     &display.handle(),
//! );
//!
//! impl XdgToplevelIconHandler for State {
//!     fn set_icon(&mut self, toplevel: XdgToplevel, wl_surface: WlSurface) {
//!         dbg!(wl_surface);
//!     }
//! }
//!
//! smithay::delegate_dispatch2!(State);
//! ```

use olo_sync::Mutex;
use std::{
    collections::HashSet,
    sync::{Arc, OnceLock},
};

use wayland_protocols::xdg::{
    shell::server::xdg_toplevel::XdgToplevel,
    toplevel_icon::v1::server::{
        xdg_toplevel_icon_manager_v1::{self, XdgToplevelIconManagerV1},
        xdg_toplevel_icon_v1::{self, XdgToplevelIconV1},
    },
};

use wayland_server::{
    Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource,
    backend::{ClientId, GlobalId},
    protocol::{wl_buffer::WlBuffer, wl_surface::WlSurface},
};

use crate::{
    utils::HookId,
    wayland::{
        Dispatch2, GlobalData, GlobalDispatch2,
        compositor::{self, Cacheable},
        shell::xdg::XdgShellSurfaceUserData,
        shm::ShmBufferUserData,
    },
};

/// Handler trait for xdg toplevel icon events.
pub trait XdgToplevelIconHandler: 'static {
    /// Called when icon becomes pending, and awaits surface commit.
    /// Icon is stored in wl_surface [ToplevelIconCachedState]
    fn set_icon(&mut self, toplevel: XdgToplevel, wl_surface: WlSurface) {
        let _ = toplevel;
        let _ = wl_surface;
    }
}

/// Data associated with WlSurface
/// Represents the client pending state
///
/// ```no_run
/// use smithay::wayland::compositor;
/// use smithay::wayland::xdg_toplevel_icon::ToplevelIconCachedState;
///
/// # let wl_surface = todo!();
/// compositor::with_states(&wl_surface, |states| {
///     let mut data = states.cached_state.get::<ToplevelIconCachedState>();
///     dbg!(data.current().icon_name());
/// });
/// ```
#[derive(Debug, Clone, Default)]
pub struct ToplevelIconCachedState {
    icon: Option<XdgToplevelIconV1>,
}

impl ToplevelIconCachedState {
    fn data(&self) -> Option<&XdgToplevelIconUserData> {
        self.icon.as_ref()?.data()
    }

    /// Icon name getter
    pub fn icon_name(&self) -> Option<&str> {
        self.data()?.frozen_name.get()?.as_deref()
    }

    /// A snapshot of the remaining icon buffers and their scales.
    pub fn buffers(&self) -> Vec<(WlBuffer, i32)> {
        let Some(data) = self.data() else {
            return Vec::new();
        };
        data.inner
            .lock()
            .unwrap()
            .buffers
            .iter()
            .map(|b| (b.buffer.clone(), b.scale))
            .collect()
    }
}

impl Cacheable for ToplevelIconCachedState {
    fn commit(&mut self, _dh: &DisplayHandle) -> Self {
        self.clone()
    }

    fn merge_into(self, into: &mut Self, _dh: &DisplayHandle) {
        *into = self;
    }
}

#[derive(Debug)]
struct IconBuffer {
    buffer: WlBuffer,
    size: i32,
    scale: i32,
    hook: HookId,
}

impl IconBuffer {
    fn unregister(&self) {
        if let Some(shm) = self.buffer.data::<ShmBufferUserData>() {
            shm.remove_destruction_hook(&self.hook);
        }
    }
}

#[derive(Debug, Default)]
struct IconData {
    icon_name: Option<String>,
    buffers: Vec<IconBuffer>,
    quiet: bool,
}

impl Drop for IconData {
    fn drop(&mut self) {
        for entry in &self.buffers {
            entry.unregister();
        }
    }
}

/// User data of [XdgToplevelIconV1]
#[derive(Debug, Default)]
pub struct XdgToplevelIconUserData {
    inner: Arc<Mutex<IconData>>,
    frozen_name: OnceLock<Option<String>>,
}

impl XdgToplevelIconUserData {
    fn freeze(&self) {
        self.frozen_name
            .get_or_init(|| self.inner.lock().unwrap().icon_name.take());
    }

    fn is_immutable(&self) -> bool {
        self.frozen_name.get().is_some()
    }

    fn set_icon_name(&self, icon_name: String) {
        debug_assert!(!self.is_immutable());
        self.inner.lock().unwrap().icon_name = Some(icon_name);
    }

    fn add_buffer(&self, buffer: WlBuffer, scale: i32, shm: &ShmBufferUserData) {
        debug_assert!(!self.is_immutable());

        // Olo: gamescope releases buffers before the icon. Drop that buffer
        // from the shared list even after set_icon, and keep the client connected.
        let data = Arc::downgrade(&self.inner);
        let hook = shm.add_destruction_hook(move |_, buffer| {
            let Some(data) = data.upgrade() else { return };
            let mut inner = data.lock().unwrap();
            inner.buffers.retain(|b| b.buffer != *buffer);
            let quiet = std::mem::replace(&mut inner.quiet, true);
            drop(inner);
            if !quiet {
                tracing::warn!("xdg-toplevel-icon: dropped a buffer destroyed before its icon");
            }
        });
        let size = shm.data.width;
        let entry = IconBuffer {
            buffer,
            size,
            scale,
            hook,
        };
        let mut inner = self.inner.lock().unwrap();
        if let Some(old) = inner
            .buffers
            .iter_mut()
            .find(|b| b.size == size && b.scale == scale)
        {
            let old = std::mem::replace(old, entry);
            drop(inner);
            old.unregister();
        } else {
            inner.buffers.push(entry);
        }
    }
}

#[derive(Debug, Default)]
struct ManagerGlobalData {
    sizes: HashSet<i32>,
}

/// User data of [XdgToplevelIconManagerV1] global
#[derive(Debug)]
pub struct XdgToplevelIconManagerUserData(Arc<Mutex<ManagerGlobalData>>);

/// Delegate type for handling xdg toplevel icon events.
#[derive(Debug)]
pub struct XdgToplevelIconManager {
    global: GlobalId,
    data: Arc<Mutex<ManagerGlobalData>>,
}

impl XdgToplevelIconManager {
    /// Creates a new delegate type for handling xdg toplevel icon events.
    pub fn new<D>(display: &DisplayHandle) -> Self
    where
        D: XdgToplevelIconHandler + GlobalDispatch<XdgToplevelIconManagerV1, XdgToplevelIconManagerUserData>,
    {
        let data = Arc::new(Mutex::new(ManagerGlobalData::default()));
        let global = display
            .create_global::<D, XdgToplevelIconManagerV1, _>(1, XdgToplevelIconManagerUserData(data.clone()));
        XdgToplevelIconManager { global, data }
    }

    /// Request given icon size
    ///
    /// - `size` the edge size of the square icon in surface-local coordinates
    pub fn add_icon_size(&mut self, size: i32) {
        self.data.lock().unwrap().sizes.insert(size);
    }

    /// Replaces previously-set icon sizes with those in `sizes`
    ///
    /// The new icon sizes will only be sent to newly-bound globals, not to existing binds.
    ///
    /// - `sizes` an iterator over `i32` icon size values
    pub fn replace_icon_sizes(&mut self, sizes: impl IntoIterator<Item = i32>) {
        let mut guard = self.data.lock().unwrap();
        guard.sizes.clear();
        guard.sizes.extend(sizes);
    }

    /// Returns the [XdgToplevelIconManagerV1] global id.
    pub fn global(&self) -> GlobalId {
        self.global.clone()
    }
}

impl<D: XdgToplevelIconHandler> GlobalDispatch2<XdgToplevelIconManagerV1, D>
    for XdgToplevelIconManagerUserData
where
    D: Dispatch<XdgToplevelIconManagerV1, GlobalData>,
{
    fn bind(
        &self,
        _: &mut D,
        _: &DisplayHandle,
        _: &Client,
        resource: New<XdgToplevelIconManagerV1>,
        data_init: &mut DataInit<'_, D>,
    ) {
        let manager = data_init.init(resource, GlobalData);

        for size in self.0.lock().unwrap().sizes.iter() {
            manager.icon_size(*size);
        }
        manager.done();
    }
}

impl<D: XdgToplevelIconHandler> Dispatch2<XdgToplevelIconManagerV1, D> for GlobalData
where
    D: Dispatch<XdgToplevelIconV1, XdgToplevelIconUserData>,
{
    fn request(
        &self,
        state: &mut D,
        _: &Client,
        _resource: &XdgToplevelIconManagerV1,
        request: xdg_toplevel_icon_manager_v1::Request,
        _dh: &DisplayHandle,
        data_init: &mut DataInit<'_, D>,
    ) {
        use xdg_toplevel_icon_manager_v1::Request;

        match request {
            Request::CreateIcon { id } => {
                data_init.init(id, XdgToplevelIconUserData::default());
            }
            Request::SetIcon { toplevel, icon } => {
                let data = toplevel.data::<XdgShellSurfaceUserData>().unwrap();
                let wl_surface = data.wl_surface.clone();

                compositor::with_states(&data.wl_surface, |states| {
                    let mut state = states.cached_state.get::<ToplevelIconCachedState>();
                    let pending = state.pending();
                    match icon {
                        Some(icon) => {
                            let icon_data = icon.data::<XdgToplevelIconUserData>().unwrap();
                            icon_data.freeze();
                            pending.icon = Some(icon);
                        }
                        None => {
                            *pending = Default::default();
                        }
                    }
                });

                state.set_icon(toplevel, wl_surface);
            }
            Request::Destroy => {}
            _ => unreachable!(),
        }
    }
}

impl<D: XdgToplevelIconHandler> Dispatch2<XdgToplevelIconV1, D> for XdgToplevelIconUserData {
    fn request(
        &self,
        _state: &mut D,
        _: &Client,
        icon: &XdgToplevelIconV1,
        request: xdg_toplevel_icon_v1::Request,
        _: &DisplayHandle,
        _: &mut DataInit<'_, D>,
    ) {
        use xdg_toplevel_icon_v1::Request;

        match request {
            Request::SetName { icon_name } => {
                if self.is_immutable() {
                    icon.post_error(
                        xdg_toplevel_icon_v1::Error::Immutable,
                        "Request made after the icon has been assigned to a toplevel via 'set_icon'"
                            .to_string(),
                    );
                    return;
                }

                self.set_icon_name(icon_name);
            }
            Request::AddBuffer { buffer, scale } => {
                if self.is_immutable() {
                    icon.post_error(
                        xdg_toplevel_icon_v1::Error::Immutable,
                        "Request made after the icon has been assigned to a toplevel via 'set_icon'"
                            .to_string(),
                    );
                    return;
                }

                let Some(shm) = buffer.data::<ShmBufferUserData>() else {
                    icon.post_error(
                        xdg_toplevel_icon_v1::Error::InvalidBuffer,
                        "The wl_buffer must be backed by wl_shm".to_string(),
                    );
                    return;
                };

                if shm.data.width != shm.data.height {
                    icon.post_error(
                        xdg_toplevel_icon_v1::Error::InvalidBuffer,
                        "The wl_buffer must be a square".to_string(),
                    );
                    return;
                };

                self.add_buffer(buffer.clone(), scale, shm);
            }
            Request::Destroy => {}
            _ => unreachable!(),
        }
    }

    fn destroyed(&self, _state: &mut D, _client: ClientId, _resource: &XdgToplevelIconV1) {
        // Releasing buffers is legal now. A surface can still hold this icon,
        // so keep removing buffers until the last reference goes away.
        self.inner.lock().unwrap().quiet = true;
    }
}
