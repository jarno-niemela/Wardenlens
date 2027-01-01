//! Wardenlens web UI: a client-side rendered Leptos application compiled to WebAssembly (ADR 0010).
//!
//! The pure modules ([`routes`], [`api`]) build and test on the host. Everything that needs a browser is compiled
//! for `wasm32` only, so the host build compiles no Leptos crate.

pub mod api;
pub mod archive;
pub mod archive_open;
pub mod cameras;
pub mod day;
pub mod event_filter;
pub mod event_share;
pub mod event_stream;
pub mod layout;
pub mod mask_areas;
pub mod mask_edit;
pub mod mask_picture;
pub mod motion;
pub mod own_password;
pub mod preferences;
pub mod ready;
pub mod recent;
pub mod review;
pub mod routes;
pub mod selection;
pub mod session;
pub mod settings;
pub mod stream;
pub mod theme;
pub mod tiles;
pub mod timeline;
pub mod users;
pub mod verdict;

#[cfg(target_arch = "wasm32")]
mod access_view;
#[cfg(target_arch = "wasm32")]
mod app;
#[cfg(target_arch = "wasm32")]
mod archive_view;
#[cfg(target_arch = "wasm32")]
mod cameras_page;
#[cfg(target_arch = "wasm32")]
mod event_link;
#[cfg(target_arch = "wasm32")]
mod filter_page;
#[cfg(target_arch = "wasm32")]
mod leave_guard;
#[cfg(target_arch = "wasm32")]
mod live;
#[cfg(target_arch = "wasm32")]
mod mask_editor;
#[cfg(target_arch = "wasm32")]
mod mask_overlay;
#[cfg(target_arch = "wasm32")]
mod own_password_page;
#[cfg(target_arch = "wasm32")]
mod player;
#[cfg(target_arch = "wasm32")]
mod preferences_owner;
#[cfg(target_arch = "wasm32")]
mod recap;
#[cfg(target_arch = "wasm32")]
mod recent_page;
#[cfg(target_arch = "wasm32")]
mod recorded;
#[cfg(target_arch = "wasm32")]
mod settings_page;
#[cfg(target_arch = "wasm32")]
mod shared_socket;
#[cfg(target_arch = "wasm32")]
mod users_page;
#[cfg(target_arch = "wasm32")]
pub mod web;

/// Mounts the application. On `wasm32` it renders into the document body; on the host it does nothing, so that
/// `cargo build` and `cargo test` work for the whole workspace.
pub fn run() {
    #[cfg(target_arch = "wasm32")]
    app::mount();
}
