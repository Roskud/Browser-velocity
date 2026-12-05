//! Where the device is, for the pages that ask (`navigator.geolocation`).
//! Whether a site may ask is the browser's permission prompt, as for every
//! other permission (`permissions`); this answers once it was given.
//!
//! On Windows the position is the system's location service
//! (`Windows.Devices.Geolocation`): the user's own setting for it
//! ("Location" in Windows' privacy settings) decides, and when it is off the
//! page is told the permission was denied. Where the system has no such
//! service the page is told so (`POSITION_UNAVAILABLE`), never a made-up
//! position.
//!
//! The system is asked on a thread of its own - it can take seconds - and
//! the answer is handed to the page at the engine's next turn.

use std::cell::RefCell;
use std::rc::{Rc, Weak};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, channel};
use std::time::Duration;

use servo::{
    GeolocationDelegate, GeolocationError, GeolocationPositionData, GeolocationWatchId,
    PositionRequest, PositionWatch, WebView,
};

use crate::backend::EngineState;

/// How often a watch asks the system again.
const WATCH_EVERY: Duration = Duration::from_secs(10);

type Fix = Result<GeolocationPositionData, GeolocationError>;

/// The position now, from the system.
#[cfg(windows)]
fn locate(high_accuracy: bool) -> Fix {
    use windows::Devices::Geolocation::{Geolocator, PositionAccuracy};
    // Access denied (the user's setting for location is off).
    const DENIED: i32 = 0x8007_0005_u32 as i32;
    // The system's service is asked from a thread of ours: COM first
    // (already so, or S_FALSE, is fine).
    {
        use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx};
        let _ = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
    }
    let failed = |error: windows::core::Error| {
        if error.code().0 == DENIED {
            GeolocationError::permission_denied("Location access is turned off in Windows.")
        } else {
            GeolocationError::position_unavailable(format!(
                "The system's location service failed: {}",
                error.message()
            ))
        }
    };
    let locator = Geolocator::new().map_err(failed)?;
    locator
        .SetDesiredAccuracy(if high_accuracy {
            PositionAccuracy::High
        } else {
            PositionAccuracy::Default
        })
        .map_err(failed)?;
    let position = locator
        .GetGeopositionAsync()
        .and_then(|operation| operation.join())
        .map_err(failed)?;
    let coordinate = position.Coordinate().map_err(failed)?;
    let at = coordinate
        .Point()
        .and_then(|point| point.Position())
        .map_err(failed)?;
    let number = |value: windows::core::Result<windows::Foundation::IReference<f64>>| {
        value
            .ok()
            .and_then(|value| value.Value().ok())
            .filter(|value| value.is_finite())
    };
    Ok(GeolocationPositionData {
        accuracy: coordinate.Accuracy().map_err(failed)?.max(0.0),
        latitude: at.Latitude,
        longitude: at.Longitude,
        altitude: Some(at.Altitude).filter(|altitude| altitude.is_finite()),
        altitude_accuracy: number(coordinate.AltitudeAccuracy()).map(|value| value.max(0.0)),
        heading: number(coordinate.Heading()),
        speed: number(coordinate.Speed()).map(|value| value.max(0.0)),
    })
}

#[cfg(not(windows))]
fn locate(_high_accuracy: bool) -> Fix {
    Err(GeolocationError::position_unavailable(
        "This system has no location service Velocity can ask.",
    ))
}

enum Job {
    Once(Receiver<Fix>, Option<PositionRequest>),
    Watch {
        fixes: Receiver<Fix>,
        watch: PositionWatch,
        stop: Arc<AtomicBool>,
    },
}

/// The engine's answer to pages that ask where the device is.
pub struct Locator {
    jobs: RefCell<Vec<Job>>,
    engine: Weak<EngineState>,
}

impl Locator {
    pub fn new(engine: Weak<EngineState>) -> Rc<Locator> {
        Rc::new(Locator {
            jobs: RefCell::new(Vec::new()),
            engine,
        })
    }

    /// Wakes the engine's loop, from the thread that asked the system.
    fn waker(&self) -> Option<impl Fn() + Send + 'static> {
        self.engine.upgrade().map(|engine| engine.waker())
    }

    /// Hands the pages what the system answered, at the engine's turn.
    pub fn pass(&self) {
        let mut jobs = self.jobs.borrow_mut();
        let mut index = 0;
        while index < jobs.len() {
            let done = match &mut jobs[index] {
                Job::Once(fix, request) => match fix.try_recv() {
                    Ok(answer) => {
                        if let Some(request) = request.take() {
                            match answer {
                                Ok(position) => request.success(position),
                                Err(error) => request.failure(error),
                            }
                        }
                        true
                    }
                    Err(std::sync::mpsc::TryRecvError::Empty) => false,
                    Err(std::sync::mpsc::TryRecvError::Disconnected) => true,
                },
                Job::Watch { fixes, watch, .. } => {
                    while let Ok(answer) = fixes.try_recv() {
                        match answer {
                            Ok(position) => watch.update(position),
                            Err(error) => watch.error(error),
                        }
                    }
                    false
                }
            };
            if done {
                jobs.remove(index);
            } else {
                index += 1;
            }
        }
    }
}

impl GeolocationDelegate for Locator {
    fn request_position(&self, _webview: WebView, request: PositionRequest) {
        let high = request.options().high_accuracy;
        let (send, receive) = channel();
        let Some(wake) = self.waker() else {
            return request.failure(GeolocationError::position_unavailable(
                "The engine is closing.",
            ));
        };
        let spawned = std::thread::Builder::new()
            .name("geolocation".into())
            .spawn(move || {
                if send.send(locate(high)).is_ok() {
                    wake();
                }
            });
        match spawned {
            Ok(_) => self
                .jobs
                .borrow_mut()
                .push(Job::Once(receive, Some(request))),
            Err(error) => request.failure(GeolocationError::position_unavailable(format!(
                "The location could not be asked for: {error}"
            ))),
        }
    }

    fn start_watch(&self, _webview: WebView, watch: PositionWatch) {
        let high = watch.options().high_accuracy;
        let (send, fixes) = channel();
        let stop = Arc::new(AtomicBool::new(false));
        let Some(wake) = self.waker() else {
            return watch.error(GeolocationError::position_unavailable(
                "The engine is closing.",
            ));
        };
        let ends = stop.clone();
        let spawned = std::thread::Builder::new()
            .name("geolocation-watch".into())
            .spawn(move || {
                while !ends.load(Ordering::Relaxed) {
                    if send.send(locate(high)).is_err() {
                        return;
                    }
                    wake();
                    let mut waited = Duration::ZERO;
                    while waited < WATCH_EVERY && !ends.load(Ordering::Relaxed) {
                        std::thread::sleep(Duration::from_millis(250));
                        waited += Duration::from_millis(250);
                    }
                }
            });
        match spawned {
            Ok(_) => self
                .jobs
                .borrow_mut()
                .push(Job::Watch { fixes, watch, stop }),
            Err(error) => watch.error(GeolocationError::position_unavailable(format!(
                "The location could not be asked for: {error}"
            ))),
        }
    }

    fn stop_watch(&self, _webview: WebView, id: &GeolocationWatchId) {
        self.jobs.borrow_mut().retain(|job| match job {
            Job::Watch { watch, stop, .. } if watch.id() == *id => {
                stop.store(true, Ordering::Relaxed);
                false
            }
            _ => true,
        });
    }
}
