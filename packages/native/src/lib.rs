#![deny(clippy::all)]

#[cfg(all(
    not(all(target_arch = "wasm32", target_os = "unknown")),
    not(feature = "test-support")
))]
use napi::bindgen_prelude::*;
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
use napi_derive::napi;

mod accessibility;
mod automation;
mod canvas;
// Canvas 2D math, ported verbatim from packages/vue/src/canvas/. Public so
// the napi context layer (canvas2d/context.rs) can build on it; until that
// lands only its own tests call it, and a private module would dead-code-warn.
pub mod canvas2d;
mod color;
mod custom_elements;
mod diff;
mod element_tree;
mod markdown;
mod motion;
mod notifications;
mod open_urls;
mod renderer;
mod hotkeys;
mod tray;
mod url_scheme;
// The data model is public so `examples/bench_serde.rs` measures the real
// types instead of a copy that silently drifts from them.
pub mod retained_tree;
pub mod style;
mod syntax;
mod text;
mod theme;

#[cfg(all(
    feature = "test-support",
    not(all(target_arch = "wasm32", target_os = "unknown"))
))]
mod test_renderer;
mod app_menu;

pub use custom_elements::{
    custom_surface, register_custom_element, wire_standard_events, CustomElement,
    CustomElementConstructor, CustomElementFactory, CustomRenderContext,
    RegisterCustomElementError,
};
pub use element_tree::*;
/// The GPUI this renderer is built on. Custom elements must use this copy:
/// a second GPUI in the same addon can't draw into GPUIV's window.
pub use gpui;
pub use renderer::*;
pub use style::*;

#[cfg(all(
    not(all(target_arch = "wasm32", target_os = "unknown")),
    any(test, not(feature = "test-support"))
))]
const TEST_GPUIX_RENDERER_UNAVAILABLE: &str = concat!(
    "TestGpuixRenderer is not available in this build because it was built without the test-support feature. ",
    "Rebuild @gpuiv/native with test-support (the default; `bun run build`). ",
    "GpuixRenderer still works."
);

/// True only when this binary compiled the real GPU test renderer.
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
#[napi]
pub fn has_test_gpuix_renderer() -> bool {
    cfg!(all(
        feature = "test-support",
        not(all(target_arch = "wasm32", target_os = "unknown"))
    ))
}

#[cfg(all(
    not(all(target_arch = "wasm32", target_os = "unknown")),
    not(feature = "test-support")
))]
#[napi]
pub struct TestGpuixRenderer;

#[cfg(all(
    not(all(target_arch = "wasm32", target_os = "unknown")),
    not(feature = "test-support")
))]
#[napi]
impl TestGpuixRenderer {
    #[napi(constructor)]
    pub fn new(_width: Option<f64>, _height: Option<f64>) -> Result<Self> {
        Err(Error::from_reason(TEST_GPUIX_RENDERER_UNAVAILABLE))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unavailable_message_explains_missing_test_support() {
        assert!(TEST_GPUIX_RENDERER_UNAVAILABLE.contains("without the test-support feature"));
        assert!(TEST_GPUIX_RENDERER_UNAVAILABLE.contains("`bun run build`"));
        assert!(TEST_GPUIX_RENDERER_UNAVAILABLE.contains("GpuixRenderer still works"));
    }

    #[test]
    fn has_test_gpuix_renderer_matches_real_impl() {
        assert_eq!(
            has_test_gpuix_renderer(),
            cfg!(all(
                feature = "test-support",
                not(all(target_arch = "wasm32", target_os = "unknown"))
            ))
        );
    }
}
