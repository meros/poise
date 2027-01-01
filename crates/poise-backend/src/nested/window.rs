//! A window of the host's desktop, and its events among those of Poise's loop.

use std::io;
use std::sync::Arc;
use std::time::Duration;

use calloop::generic::Generic;
use calloop::{EventSource, Interest, Mode, Poll, PostAction, Readiness, Token, TokenFactory};
use poise_render::RenderError;
use poise_render::gles::{GlDevice, GlTarget, GlWindow};
use winit::application::ApplicationHandler;
use winit::dpi::LogicalSize;
use winit::error::OsError;
use winit::event::WindowEvent as Event;
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop};
use winit::platform::pump_events::{EventLoopExtPumpEvents, PumpStatus};
use winit::platform::x11::ActiveEventLoopExtX11;
use winit::window::{Window, WindowId};

use super::events::{Translate, WindowEvent};
use crate::desktop_compat::monotonic_now;

/// The window that Poise is in.
pub(crate) struct HostWindow {
    gl: GlWindow,
    window: Arc<Window>,
}

impl HostWindow {
    /// Opens it. What is done in it comes from the second, on the loop that has it.
    pub fn open() -> Result<(Self, GlDevice, WindowEvents), Box<dyn std::error::Error>> {
        let mut events = WindowEvents::new()?;
        events.pump();
        let opened = events.app.window.take();
        let window = Arc::new(opened.ok_or("the host's desktop is not there")??);
        let (device, gl) = GlDevice::in_window(&window, window.inner_size().into())?;
        Ok((Self { gl, window }, device, events))
    }

    /// In pixels.
    pub fn size(&self) -> (u32, u32) {
        self.window.inner_size().into()
    }

    /// The next picture, which `device` draws.
    pub fn target(&mut self, device: &mut GlDevice) -> Result<GlTarget<'_>, RenderError> {
        let size = self.size();
        device.target_on(&mut self.gl, size)
    }

    /// Shows what was drawn.
    pub fn show(&mut self) -> Result<(), RenderError> {
        self.window.pre_present_notify();
        self.gl.show()
    }
}

/// The events of the window, with the time of each on the kernel's monotonic clock.
pub(crate) struct WindowEvents {
    winit: Generic<EventLoop<()>>,
    app: App,
    /// For events that winit had before the loop went to sleep.
    early: Option<Token>,
}

#[derive(Default)]
struct App {
    /// Until [`HostWindow::open`] has it.
    window: Option<Result<Window, OsError>>,
    translate: Translate,
    told: Vec<(Duration, WindowEvent)>,
}

impl WindowEvents {
    fn new() -> Result<Self, winit::error::EventLoopError> {
        let winit = EventLoop::new()?;
        winit.set_control_flow(ControlFlow::Poll);
        Ok(Self {
            winit: Generic::new(winit, Interest::READ, Mode::Level),
            app: App::default(),
            early: None,
        })
    }

    /// Takes what winit has, without waiting.
    fn pump(&mut self) -> PumpStatus {
        // SAFETY: the loop is not dropped here, so its file stays open.
        let winit = unsafe { self.winit.get_mut() };
        winit.pump_app_events(Some(Duration::ZERO), &mut self.app)
    }
}

impl ApplicationHandler for App {
    fn resumed(&mut self, winit: &ActiveEventLoop) {
        let wanted = Window::default_attributes()
            .with_inner_size(LogicalSize::new(1280.0, 800.0))
            .with_title("Poise");
        let window = winit.create_window(wanted);
        if let Ok(window) = &window {
            self.translate.size = window.inner_size().into();
        }
        self.translate.x11 = winit.is_x11();
        self.window = Some(window);
    }

    fn window_event(&mut self, _: &ActiveEventLoop, _: WindowId, event: Event) {
        let told = &mut self.told;
        self.translate
            .event(&event, &mut |event| told.push((monotonic_now(), event)));
    }
}

impl EventSource for WindowEvents {
    type Event = (Duration, WindowEvent);
    type Metadata = ();
    type Ret = ();
    type Error = io::Error;

    const NEEDS_EXTRA_LIFECYCLE_EVENTS: bool = true;

    /// Drawing reads from the host too, and may leave events for the window behind that wake nobody.
    fn before_sleep(&mut self) -> calloop::Result<Option<(Readiness, Token)>> {
        self.pump();
        let waits = !self.app.told.is_empty();
        Ok(self
            .early
            .filter(|_| waits)
            .map(|token| (Readiness::EMPTY, token)))
    }

    fn process_events<F>(
        &mut self,
        _: Readiness,
        _: Token,
        mut callback: F,
    ) -> io::Result<PostAction>
    where
        F: FnMut(Self::Event, &mut ()),
    {
        let status = self.pump();
        for event in self.app.told.drain(..) {
            callback(event, &mut ());
        }
        Ok(match status {
            PumpStatus::Continue => PostAction::Continue,
            PumpStatus::Exit(_) => PostAction::Remove,
        })
    }

    fn register(&mut self, poll: &mut Poll, tokens: &mut TokenFactory) -> calloop::Result<()> {
        self.early = Some(tokens.token());
        self.winit.register(poll, tokens)
    }

    fn reregister(&mut self, poll: &mut Poll, tokens: &mut TokenFactory) -> calloop::Result<()> {
        self.early = Some(tokens.token());
        self.winit.reregister(poll, tokens)
    }

    fn unregister(&mut self, poll: &mut Poll) -> calloop::Result<()> {
        self.early = None;
        self.winit.unregister(poll)
    }
}
