//! Olo: the client side of olo-surface-sight-v1 (`protocols/`): whether
//! a person sees a window (`WindowCx::watch_sight`). Each watch is an
//! `olo_surface_sight_v1` whose user data is what hears its events.

use std::time::Duration;

use wayland_client::{Connection, Dispatch, QueueHandle, WEnum, delegate_noop};

use super::client::WaylandClientStatePtr;
use crate::{SightEnd, SightEvent, sight::SightCallback};

/// Olo's own protocol, as wayland-scanner makes it.
#[allow(non_upper_case_globals, non_camel_case_types, unused_imports, dead_code, missing_docs, clippy::all)]
pub(crate) mod protocol {
    use wayland_client::{self, protocol::*};
    pub mod __interfaces {
        use wayland_client::{backend as wayland_backend, protocol::__interfaces::*};
        wayland_scanner::generate_interfaces!("protocols/olo-surface-sight-v1.xml");
    }
    use self::__interfaces::*;
    wayland_scanner::generate_client_code!("protocols/olo-surface-sight-v1.xml");
}

use protocol::olo_surface_sight_v1::{End, Event, Hidden};
pub(crate) use protocol::{olo_surface_sight_manager_v1::OloSurfaceSightManagerV1, olo_surface_sight_v1::OloSurfaceSightV1};

delegate_noop!(WaylandClientStatePtr: ignore OloSurfaceSightManagerV1);

impl Dispatch<OloSurfaceSightV1, SightCallback> for WaylandClientStatePtr {
    fn event(_: &mut Self, _: &OloSurfaceSightV1, event: Event, f: &SightCallback, _: &Connection, _: &QueueHandle<Self>) {
        f(match event {
            Event::Shown { tv_sec_hi, tv_sec_lo, tv_nsec, local } => {
                let secs = (u64::from(tv_sec_hi) << 32) | u64::from(tv_sec_lo);
                // (Added, not `Duration::new`, which panics when the
                // nanoseconds carried over overflow the seconds.)
                let at = Duration::from_secs(secs).saturating_add(Duration::from_nanos(u64::from(tv_nsec)));
                SightEvent::Shown { local: local != 0, at }
            }
            Event::Hidden { why } => SightEvent::Hidden(hidden(why)),
            Event::Lost { why } => SightEvent::Lost(hidden(why)),
            Event::Checked { serial, seen, why } => SightEvent::Checked { serial, seen: if seen == 1 { Ok(()) } else { Err(hidden(why)) } },
            Event::Ended { why } => SightEvent::Ended(match why {
                WEnum::Value(End::SurfaceGone) => SightEnd::SurfaceGone,
                WEnum::Value(End::NotAWindow) => SightEnd::NotAWindow,
                WEnum::Value(End::TooMany) => SightEnd::TooMany,
                // (A reason this build doesn't know: ended all the same.)
                _ => SightEnd::Unsupported,
            }),
        });
    }
}

/// What hid a window, as the kit's protocol names it; a reason this build
/// doesn't know is taken as `Covered`, the cautious answer.
fn hidden(why: WEnum<Hidden>) -> olo_protocol::Hidden {
    use olo_protocol::Hidden as H;
    match why {
        WEnum::Value(Hidden::NoWindow) => H::NoWindow,
        WEnum::Value(Hidden::NotDrawn) => H::NotDrawn,
        WEnum::Value(Hidden::Minimized) => H::Minimized,
        WEnum::Value(Hidden::Rolled) => H::Rolled,
        WEnum::Value(Hidden::Away) => H::Away,
        WEnum::Value(Hidden::BehindTab) => H::BehindTab,
        WEnum::Value(Hidden::Covered) => H::Covered,
        WEnum::Value(Hidden::Overlay) => H::Overlay,
        WEnum::Value(Hidden::OffScreen) => H::OffScreen,
        WEnum::Value(Hidden::ScreenOff) => H::ScreenOff,
        WEnum::Value(Hidden::ScreenSaver) => H::ScreenSaver,
        WEnum::Value(Hidden::Locked) => H::Locked,
        WEnum::Value(Hidden::Disconnected) => H::Disconnected,
        WEnum::Value(Hidden::Moved) => H::Moved,
        _ => H::Covered,
    }
}
