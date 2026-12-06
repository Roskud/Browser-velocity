//! What Servo draws into one window of the browser.
//!
//! A window of the browser holds several views - its toolbar, the tab shown,
//! a popup - each in its own rectangle, one above the other. With WebView2
//! each is a window of its own the system puts together; Servo draws into
//! the browser's window itself. So each view gets a picture of its own (an
//! offscreen rendering context of the window's), and the window is put
//! together here: the views shown, bottom to top, each into its rectangle.

use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};

use dpi::PhysicalSize;
use euclid::{Point2D, Rect, Size2D};
use glow::HasContext;
use servo::{OffscreenRenderingContext, RenderingContext, WebView, WindowRenderingContext};
use tao::window::{Window, WindowId};
use velocity_browser::browser::layout::Rect as LogicalRect;

/// One view in a window: its picture and where it goes.
pub struct Layer {
    pub picture: Rc<OffscreenRenderingContext>,
    /// Where the view is, in the window's logical pixels.
    pub bounds: Cell<LogicalRect>,
    pub visible: Cell<bool>,
    /// The view's WebView, once made.
    pub webview: RefCell<Option<WebView>>,
}

impl Layer {
    /// The view's rectangle in the window's physical pixels.
    pub fn physical_rect(&self, scale: f64) -> Rect<i32, euclid::UnknownUnit> {
        let bounds = self.bounds.get();
        let x = (bounds.x * scale).round() as i32;
        let y = (bounds.y * scale).round() as i32;
        let width = (bounds.width.max(0.0) * scale).round() as i32;
        let height = (bounds.height.max(0.0) * scale).round() as i32;
        Rect::new(Point2D::new(x, y), Size2D::new(width.max(1), height.max(1)))
    }

    /// Does the view take a point of the window (physical pixels)?
    pub fn contains(&self, scale: f64, x: f64, y: f64) -> bool {
        let rect = self.physical_rect(scale);
        self.visible.get()
            && x >= rect.origin.x as f64
            && y >= rect.origin.y as f64
            && x < (rect.origin.x + rect.size.width) as f64
            && y < (rect.origin.y + rect.size.height) as f64
    }

    /// The size the view's picture is to have.
    pub fn picture_size(&self, scale: f64) -> PhysicalSize<u32> {
        let rect = self.physical_rect(scale);
        PhysicalSize::new(rect.size.width as u32, rect.size.height as u32)
    }
}

/// A window of the browser as Servo draws it.
pub struct Surface {
    pub window: WindowId,
    pub context: Rc<WindowRenderingContext>,
    /// The window's scale factor (physical pixels per logical pixel).
    pub scale: Cell<f64>,
    /// The window's system handle (Windows: its `HWND`), for the system's
    /// own windows to be put over it; 0 where there is none.
    pub native: isize,
    /// What shows where no view is: the browser's background.
    pub background: Cell<(u8, u8, u8, u8)>,
    /// The views, bottom first.
    layers: RefCell<Vec<Weak<Layer>>>,
    /// The window was destroyed (`WindowEvent::Destroyed`).
    gone: Cell<bool>,
}

#[cfg(windows)]
#[link(name = "user32")]
unsafe extern "system" {
    fn IsWindow(hwnd: isize) -> i32;
}

impl Surface {
    pub fn new(window: &Window) -> Result<Surface, String> {
        use raw_window_handle::{HasDisplayHandle, HasWindowHandle};
        let display = window.display_handle().map_err(|err| err.to_string())?;
        let handle = window.window_handle().map_err(|err| err.to_string())?;
        let size = window.inner_size();
        let size = PhysicalSize::new(size.width.max(1), size.height.max(1));
        let context = WindowRenderingContext::new(display, handle, size)
            .map_err(|err| format!("no rendering context for the window: {err:?}"))?;
        let native = match handle.as_raw() {
            raw_window_handle::RawWindowHandle::Win32(handle) => handle.hwnd.get(),
            _ => 0,
        };
        Ok(Surface {
            native,
            window: window.id(),
            context: Rc::new(context),
            scale: Cell::new(window.scale_factor()),
            background: Cell::new(velocity_browser::webview::host::BACKGROUND),
            layers: RefCell::new(Vec::new()),
            gone: Cell::new(false),
        })
    }

    /// A new view's picture, at the top.
    pub fn add_layer(&self, bounds: LogicalRect, visible: bool) -> Rc<Layer> {
        let scale = self.scale.get();
        let layer = Layer {
            picture: Rc::new(self.context.offscreen_context(PhysicalSize::new(1, 1))),
            bounds: Cell::new(bounds),
            visible: Cell::new(visible),
            webview: RefCell::new(None),
        };
        layer.picture.resize(layer.picture_size(scale));
        let layer = Rc::new(layer);
        self.layers.borrow_mut().push(Rc::downgrade(&layer));
        layer
    }

    /// Moves a view above the others.
    pub fn raise(&self, layer: &Rc<Layer>) {
        let mut layers = self.layers.borrow_mut();
        layers.retain(|other| {
            other
                .upgrade()
                .is_some_and(|other| !Rc::ptr_eq(&other, layer))
        });
        layers.push(Rc::downgrade(layer));
    }

    /// The views still there, bottom first.
    pub fn layers(&self) -> Vec<Rc<Layer>> {
        let mut layers = self.layers.borrow_mut();
        layers.retain(|layer| layer.strong_count() > 0);
        layers.iter().filter_map(Weak::upgrade).collect()
    }

    /// The topmost view shown at a point of the window (physical pixels).
    pub fn layer_at(&self, x: f64, y: f64) -> Option<Rc<Layer>> {
        let scale = self.scale.get();
        self.layers()
            .into_iter()
            .rev()
            .find(|layer| layer.contains(scale, x, y))
    }

    /// The window was resized or moved to a screen of another scale.
    pub fn resize(&self, size: PhysicalSize<u32>, scale: f64) {
        self.scale.set(scale);
        self.context
            .resize(PhysicalSize::new(size.width.max(1), size.height.max(1)));
        for layer in self.layers() {
            // Servo resizes the picture itself, and lays the page out again
            // only when it is not that size already.
            match layer.webview.borrow().as_ref() {
                Some(webview) => webview.resize(layer.picture_size(scale)),
                None => layer.picture.resize(layer.picture_size(scale)),
            }
        }
    }

    /// The window is destroyed: nothing is drawn into it any more.
    pub fn set_gone(&self) {
        self.gone.set(true);
    }

    /// Can the window still be drawn into? A view of a closed window may
    /// outlive it for a while (a callback of Servo's holds it), and its
    /// frames still come: drawing then went to a window the system had
    /// destroyed, and ANGLE ended the process (an unreachable state in
    /// SurfaceD3D::checkForOutOfDateSwapChain, 0xC0000005 - Windows CI).
    /// The system is asked too, for the time between the window's
    /// destruction and its `Destroyed` event.
    pub fn alive(&self) -> bool {
        if self.gone.get() {
            return false;
        }
        #[cfg(windows)]
        if self.native != 0 {
            // SAFETY: IsWindow only reads whether the handle names a window.
            return unsafe { IsWindow(self.native) } != 0;
        }
        true
    }

    /// Puts the window together from the views' pictures and shows it.
    pub fn compose(&self) {
        if !self.alive() {
            return;
        }
        if let Err(err) = self.context.make_current() {
            tracing::warn!(?err, "the window's rendering context cannot be used");
            return;
        }
        self.context.prepare_for_rendering();
        let gl = self.context.glow_gl_api();
        let size = self.context.size();
        let (r, g, b, a) = self.background.get();
        // SAFETY: plain GL calls on the context made current above.
        unsafe {
            gl.viewport(0, 0, size.width as i32, size.height as i32);
            gl.clear_color(
                r as f32 / 255.0,
                g as f32 / 255.0,
                b as f32 / 255.0,
                a as f32 / 255.0,
            );
            gl.clear(glow::COLOR_BUFFER_BIT);
        }
        let scale = self.scale.get();
        for layer in self.layers() {
            if !layer.visible.get() {
                continue;
            }
            let Some(draw) = layer.picture.render_to_parent_callback() else {
                continue;
            };
            // GL counts rows from the bottom of the window.
            let rect = layer.physical_rect(scale);
            let target = Rect::new(
                Point2D::new(
                    rect.origin.x,
                    size.height as i32 - rect.origin.y - rect.size.height,
                ),
                rect.size,
            );
            draw(&gl, target);
        }
        self.context.present();
    }
}
