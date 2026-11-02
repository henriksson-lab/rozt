//! The portable renderer host shared by every native process: the local OME-Zarr session,
//! the route frames it renders, and the picks tested against them. The desktop wraps these in
//! Tauri commands; the server wraps them in HTTP and WebSocket handlers.

pub mod render_budget;
pub mod session;

pub mod render;

// The historical `routes` namespace was a forwarding-only facade over `render`. Tests remain in
// that source tree until their fixtures are split by renderer owner, but production callers use
// the canonical implementation modules directly.
#[cfg(test)]
mod routes;

pub mod comparison_slice;

#[cfg(test)]
mod overlay_gpu_tests;
