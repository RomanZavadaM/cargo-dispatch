//! Opens a trip's route in a map service with the dispatcher's own browser.

use super::*;
use cargo_dispatch_control_ui_contracts::{
    MapLinkError, MapService, OpenTripRouteInput, OpenedRoute,
};
use std::process::Command;

#[cfg(target_os = "windows")]
fn opener(url: &str) -> Command {
    let root = std::env::var_os("SystemRoot").unwrap_or_else(|| r"C:\Windows".into());
    let mut command = Command::new(Path::new(&root).join("System32").join("rundll32.exe"));
    // The address is one argument; no shell reads it.
    command.args(["url.dll,FileProtocolHandler", url]);
    command
}

#[cfg(target_os = "macos")]
fn opener(url: &str) -> Command {
    let mut command = Command::new("/usr/bin/open");
    command.arg(url);
    command
}

#[cfg(not(any(target_os = "windows", target_os = "macos")))]
fn opener(url: &str) -> Command {
    let mut command = Command::new("xdg-open");
    command.arg(url);
    command
}

/// Whether the system took the request. The window never chooses the address:
/// the service builds it from the trip.
fn open(url: &str) -> bool {
    match opener(url).spawn() {
        Ok(mut child) => {
            // Collects the finished helper process.
            std::thread::spawn(move || {
                let _ = child.wait();
            });
            true
        }
        Err(_) => false,
    }
}

impl DesktopControlService {
    /// The address of the open points of a trip, in their current order. The
    /// driver's position is not sent to the service.
    pub(crate) fn route_link(&self, token: &str, service: MapService) -> Result<String, String> {
        let trip = self.dashboard(token)?;
        let points = trip
            .points
            .iter()
            .filter(|point| !point.completed)
            .map(|point| {
                point
                    .navigation
                    .as_ref()
                    .map(|place| (place.latitude, place.longitude))
                    .ok_or_else(|| "Маршрут не відкрито: у точки нема координат".to_owned())
            })
            .collect::<Result<Vec<_>, _>>()?;
        service.route_address(&points).map_err(|error| match error {
            MapLinkError::TooFewPoints => {
                "Маршрут не відкрито: потрібні щонайменше дві невиконані точки".to_owned()
            }
            MapLinkError::TooManyPoints => {
                "Маршрут не відкрито: сервіс приймає не більше 11 точок".to_owned()
            }
        })
    }
}

#[tauri::command]
pub(crate) fn open_trip_route(
    input: OpenTripRouteInput,
    state: State<'_, DesktopControlService>,
) -> Result<OpenedRoute, String> {
    let url = state.route_link(&input.token, input.service)?;
    let opened = open(&url);
    Ok(OpenedRoute { url, opened })
}
