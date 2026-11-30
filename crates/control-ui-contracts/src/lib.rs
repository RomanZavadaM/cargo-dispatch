#![forbid(unsafe_code)]

mod problems;
pub use problems::{ProblemKind, classify_problem, localize_problem};

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RegisterTripInput {
    pub folder_path: String,
    pub token: String,
}

/// Opening a package saved by Planner; the link is used if the trip is new.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct OpenPackageInput {
    pub token: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OpenedPackage {
    pub status: ControlUiStatus,
    /// The link of the trip the package went to.
    pub token: String,
    /// The folder of a trip connected just now.
    pub folder: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct CreateManualTripPointInput {
    pub point_id: String,
    pub title: String,
    pub latitude: f64,
    pub longitude: f64,
    pub address: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct CreateManualTripInput {
    pub folder_path: String,
    pub token: String,
    pub trip_id: String,
    pub display_name: Option<String>,
    pub points: Vec<CreateManualTripPointInput>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct StartLanInput {
    pub ip: String,
    pub port: u16,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct StartGatewayInput {
    pub gateway_base_url: String,
    pub control_secret: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct GatewayStatus {
    pub base_url: String,
    pub active_sessions: usize,
    pub total_sessions: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ConfigureRoutingInput {
    pub base_url: String,
    pub map_dataset_id: String,
    pub connect_timeout_ms: u64,
    pub request_timeout_ms: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RoutingStatus {
    pub base_url: String,
    pub map_dataset_id: String,
    pub connect_timeout_ms: u64,
    pub request_timeout_ms: u64,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum RoutingAvailabilityState {
    NotConfigured,
    Ok,
    Timeout,
    EngineUnavailable,
    DatasetMissing,
    EngineError,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RoutingProbeResult {
    pub state: RoutingAvailabilityState,
    pub engine_version: Option<String>,
    pub tileset_last_modified: Option<u64>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ListenerMode {
    Loopback,
    Lan,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ListenerStatus {
    pub mode: ListenerMode,
    pub address: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct SessionStatus {
    pub trip_id: String,
    pub token: String,
    pub display_name: String,
    pub endpoint_id: Option<String>,
    pub endpoint_label: Option<String>,
    pub vehicle_label: Option<String>,
    pub vehicle_type: Option<String>,
    pub routing_profile: Option<DashboardVehicleRoutingProfile>,
    pub driver_url: Option<String>,
    pub public_driver_url: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct UpdateSessionMetadataInput {
    pub token: String,
    pub display_name: String,
    pub endpoint_id: Option<String>,
    pub endpoint_label: Option<String>,
    pub vehicle_label: Option<String>,
    pub vehicle_type: Option<String>,
}

/// Range of `max_speed_kmh` accepted for a new routing calculation. The desktop
/// backend enforces the same bounds through the geo contract.
pub const MIN_ROUTING_MAX_SPEED_KMH: f64 = 10.0;
pub const MAX_ROUTING_MAX_SPEED_KMH: f64 = 252.0;

#[must_use]
pub fn is_supported_max_speed_kmh(value: f64) -> bool {
    (MIN_ROUTING_MAX_SPEED_KMH..=MAX_ROUTING_MAX_SPEED_KMH).contains(&value)
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum RoutingTollPreference {
    Allow,
    PreferAvoid,
    Avoid,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct DashboardVehicleRoutingProfile {
    pub height_m: Option<f64>,
    pub width_m: Option<f64>,
    pub length_m: Option<f64>,
    pub gross_weight_t: Option<f64>,
    pub axle_load_t: Option<f64>,
    pub axle_count: Option<u8>,
    pub hazmat: bool,
    pub hgv: bool,
    pub exclude_unpaved: bool,
    pub prefer_truck_routes: bool,
    pub toll_preference: RoutingTollPreference,
    pub max_speed_kmh: Option<f64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct UpdateRoutingContextInput {
    pub token: String,
    pub profile: Option<DashboardVehicleRoutingProfile>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ControlUiStatus {
    pub listener: Option<ListenerStatus>,
    pub gateway: Option<GatewayStatus>,
    pub routing: Option<RoutingStatus>,
    pub sessions: Vec<SessionStatus>,
}

/// One address the dispatcher can hand to a driver.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DriverLink {
    pub trip_name: String,
    pub url: String,
    pub through_internet: bool,
}

impl ControlUiStatus {
    /// The current state of one session. A rendered session card reads what it
    /// shows through this lookup, so it follows changes such as the Driver URL
    /// appearing after the listener starts without being rebuilt.
    #[must_use]
    pub fn session(&self, token: &str) -> Option<&SessionStatus> {
        self.sessions.iter().find(|session| session.token == token)
    }

    /// Every Driver URL that is available now, per trip, the internet one first.
    #[must_use]
    pub fn driver_links(&self) -> Vec<DriverLink> {
        self.sessions
            .iter()
            .flat_map(|session| {
                [
                    (session.public_driver_url.as_ref(), true),
                    (session.driver_url.as_ref(), false),
                ]
                .into_iter()
                .filter_map(|(url, through_internet)| {
                    url.map(|url| DriverLink {
                        trip_name: session.display_name.clone(),
                        url: url.clone(),
                        through_internet,
                    })
                })
            })
            .collect()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct DashboardNavigation {
    pub latitude: f64,
    pub longitude: f64,
    pub address: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct DashboardPoint {
    pub point_id: String,
    pub sequence: u32,
    pub title: String,
    pub completed: bool,
    pub navigation: Option<DashboardNavigation>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct DashboardLocation {
    pub latitude: f64,
    pub longitude: f64,
    pub accuracy_m: Option<f64>,
    pub observed_at_unix_ms: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum DashboardDocumentDirection {
    FromOperator,
    FromDriver,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct DashboardDocument {
    pub document_id: String,
    pub direction: DashboardDocumentDirection,
    pub original_name: String,
    pub mime_type: String,
    pub size: u64,
    pub point_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct DashboardRoadGeometryPoint {
    pub latitude: f64,
    pub longitude: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct DashboardRoutingIdentity {
    pub engine: String,
    pub engine_version: String,
    pub map_dataset_id: String,
    pub profile_fingerprint: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct DashboardRoadGeometry {
    pub routing: DashboardRoutingIdentity,
    pub points: Vec<DashboardRoadGeometryPoint>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct DashboardPlanningCargo {
    pub cargo_id: String,
    pub title: String,
    pub weight_kg: Option<u32>,
    pub pallets: Option<u16>,
    pub pickup_point_id: Option<String>,
    pub unload_point_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct DashboardPlanningBasis {
    pub vehicle_type: String,
    pub cargos: Vec<DashboardPlanningCargo>,
    pub route_estimate: Option<DashboardRouteEstimate>,
}

/// Distance and driving time as the plan states them.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub struct DashboardRouteEstimate {
    pub distance_m: Option<u32>,
    /// Entered by the operator; otherwise measured in straight lines.
    pub distance_typed: bool,
    pub drive_minutes: Option<u32>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct DashboardActualContext {
    pub display_name: Option<String>,
    pub endpoint_id: Option<String>,
    pub endpoint_label: Option<String>,
    pub vehicle_label: Option<String>,
    pub vehicle_type: Option<String>,
    pub routing_profile: Option<DashboardVehicleRoutingProfile>,
}

/// Distance and driving time the dispatcher entered for this trip.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub struct DashboardDispatchFigures {
    pub distance_m: Option<u32>,
    pub drive_minutes: Option<u32>,
    /// The route changed after the figures were entered.
    pub order_changed: bool,
}

/// Both values empty remove the dispatcher's figures.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct DispatchFiguresInput {
    pub token: String,
    pub based_on_version: u64,
    pub based_on_revision: u64,
    pub distance_m: Option<u32>,
    pub drive_minutes: Option<u32>,
}

/// Reads the two fields as typed: kilometres with a comma or a point, time as
/// `9:15`. An empty field gives no value; `None` means a field cannot be read.
#[must_use]
pub fn parse_figures(distance_km: &str, drive_time: &str) -> Option<(Option<u32>, Option<u32>)> {
    let plain: String = distance_km
        .chars()
        .filter(|ch| !ch.is_whitespace())
        .collect();
    let distance = if plain.is_empty() {
        None
    } else {
        let km: f64 = plain.replace(',', ".").parse().ok()?;
        if !(0.001..=100_000.0).contains(&km) {
            return None;
        }
        // Within the checked range the metres fit into u32.
        Some((km * 1000.0).round() as u32)
    };
    let time = drive_time.trim();
    let minutes = if time.is_empty() {
        None
    } else {
        let (hours, minutes) = time.split_once(':')?;
        let digits = |part: &str| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit());
        if !digits(hours) || !digits(minutes) || hours.len() > 4 || minutes.len() != 2 {
            return None;
        }
        let (hours, minutes): (u32, u32) = (hours.parse().ok()?, minutes.parse().ok()?);
        if minutes >= 60 || (hours == 0 && minutes == 0) {
            return None;
        }
        Some(hours * 60 + minutes)
    };
    Some((distance, minutes))
}

/// An open point to change, or a new one to append to the route.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct SavePointInput {
    pub token: String,
    pub based_on_version: u64,
    pub point_id: String,
    pub is_new: bool,
    pub title: String,
    /// Latitude and longitude; none keeps those of an existing point.
    pub coordinates: Option<(f64, f64)>,
    pub address: Option<String>,
}

/// Latitude and longitude in one line, as map services show them:
/// `50.45010, 30.52340`. The fraction is separated by a point.
#[must_use]
pub fn parse_coordinates(text: &str) -> Option<(f64, f64)> {
    let mut parts = text
        .split(|ch: char| ch == ',' || ch == ';' || ch.is_whitespace())
        .filter(|part| !part.is_empty());
    let latitude: f64 = parts.next()?.parse().ok()?;
    let longitude: f64 = parts.next()?.parse().ok()?;
    let inside = (-90.0..=90.0).contains(&latitude) && (-180.0..=180.0).contains(&longitude);
    (parts.next().is_none() && inside).then_some((latitude, longitude))
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct TripDashboard {
    pub trip_id: String,
    pub trip_version: u64,
    pub local_route_revision: u64,
    pub planning_basis: Option<DashboardPlanningBasis>,
    pub dispatch_figures: Option<DashboardDispatchFigures>,
    pub actual_context: DashboardActualContext,
    pub points: Vec<DashboardPoint>,
    pub road_geometry: Option<DashboardRoadGeometry>,
    pub documents: Vec<DashboardDocument>,
    pub latest_location: Option<DashboardLocation>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SessionInput {
    pub token: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SaveDocumentInput {
    pub token: String,
    pub document_id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ReorderRouteInput {
    pub token: String,
    pub based_on_revision: u64,
    pub open_point_ids: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct OperatorDocumentInput {
    pub token: String,
    pub document_id: String,
    pub source_path: String,
    pub original_name: String,
    pub mime_type: String,
    pub point_id: Option<String>,
    pub created_at_unix_ms: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PickedFile {
    pub path: String,
    pub original_name: String,
    pub mime_type: String,
}

/// One step of the "what to do next" helper in the Control access area.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AccessStep {
    Connect,
    AddTrip,
    ShareLink,
}

/// Order of the helper steps and which of them are already done.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AccessGuide {
    pub order: [AccessStep; 3],
    pub connected: bool,
    pub has_trip: bool,
}

impl AccessGuide {
    /// The Gateway refuses to start without a trip and refuses new trips while it
    /// runs, so over the internet trips come first. Locally sharing comes first.
    #[must_use]
    pub fn new(
        through_internet: bool,
        has_trip: bool,
        listener_on: bool,
        gateway_on: bool,
    ) -> Self {
        let (order, connected) = if through_internet {
            (
                [
                    AccessStep::AddTrip,
                    AccessStep::Connect,
                    AccessStep::ShareLink,
                ],
                gateway_on,
            )
        } else {
            (
                [
                    AccessStep::Connect,
                    AccessStep::AddTrip,
                    AccessStep::ShareLink,
                ],
                listener_on,
            )
        };
        Self {
            order,
            connected,
            has_trip,
        }
    }

    #[must_use]
    pub fn is_done(&self, step: AccessStep) -> bool {
        match step {
            AccessStep::Connect => self.connected,
            AccessStep::AddTrip => self.has_trip,
            AccessStep::ShareLink => false,
        }
    }

    #[must_use]
    pub fn current(&self) -> AccessStep {
        self.order
            .into_iter()
            .find(|step| !self.is_done(*step))
            .unwrap_or(AccessStep::ShareLink)
    }
}

/// A file size the dispatcher can read, with the units of the interface language.
#[must_use]
pub fn format_file_size(locale: &str, bytes: u64) -> String {
    let [plain, kilo, mega] = if locale.starts_with("uk") {
        ["Б", "КБ", "МБ"]
    } else if locale.starts_with("fr") {
        ["o", "Ko", "Mo"]
    } else {
        ["B", "KB", "MB"]
    };
    if bytes < 1024 {
        format!("{bytes} {plain}")
    } else if bytes < 1024 * 1024 {
        format!("{:.1} {kilo}", bytes as f64 / 1024.0)
    } else {
        format!("{:.1} {mega}", bytes as f64 / (1024.0 * 1024.0))
    }
}

/// The number and name of a stop; the internal code only when the stop is unknown.
#[must_use]
pub fn point_label(points: &[DashboardPoint], point_id: &str) -> String {
    points
        .iter()
        .find(|point| point.point_id == point_id)
        .map_or_else(
            || point_id.to_owned(),
            |point| format!("{}. {}", point.sequence, point.title),
        )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn session() -> SessionStatus {
        SessionStatus {
            trip_id: "41".repeat(16),
            token: "trip-0000000000000001".to_owned(),
            display_name: "trip-41414141".to_owned(),
            endpoint_id: None,
            endpoint_label: None,
            vehicle_label: None,
            vehicle_type: None,
            routing_profile: None,
            driver_url: None,
            public_driver_url: None,
        }
    }

    fn status(sessions: Vec<SessionStatus>) -> ControlUiStatus {
        ControlUiStatus {
            listener: None,
            gateway: None,
            routing: None,
            sessions,
        }
    }

    #[test]
    fn session_is_found_by_token_with_its_new_driver_url() {
        let before = status(vec![session()]);
        let token = session().token;
        assert_eq!(before.session(&token).unwrap().driver_url, None);

        let mut local = session();
        local.driver_url = Some("http://local.invalid/driver/t".to_owned());
        let after = status(vec![local.clone()]);
        assert_eq!(after.session(&token), Some(&local));
        assert_eq!(after.session("trip-unknown-000000"), None);
    }

    #[test]
    fn driver_links_list_every_available_address() {
        assert!(status(vec![session()]).driver_links().is_empty());

        let mut first = session();
        first.driver_url = Some("http://local.invalid/driver/a".to_owned());
        first.public_driver_url = Some("https://public.invalid/driver/a".to_owned());
        let mut second = session();
        second.display_name = "second".to_owned();
        second.driver_url = Some("http://local.invalid/driver/b".to_owned());

        let current = status(vec![first, second]);
        let links = current.driver_links();
        let shown: Vec<_> = links
            .iter()
            .map(|link| (link.url.as_str(), link.through_internet))
            .collect();
        assert_eq!(
            shown,
            [
                ("https://public.invalid/driver/a", true),
                ("http://local.invalid/driver/a", false),
                ("http://local.invalid/driver/b", false),
            ]
        );
        assert_eq!(links[0].trip_name, "trip-41414141");
        assert_eq!(links[2].trip_name, "second");
    }

    #[test]
    fn local_access_switches_sharing_on_before_adding_a_trip() {
        let start = AccessGuide::new(false, false, false, false);
        assert_eq!(start.current(), AccessStep::Connect);
        assert_eq!(
            AccessGuide::new(false, false, true, false).current(),
            AccessStep::AddTrip
        );
        assert_eq!(
            AccessGuide::new(false, true, true, false).current(),
            AccessStep::ShareLink
        );
    }

    #[test]
    fn internet_access_adds_trips_before_the_gateway() {
        assert_eq!(
            AccessGuide::new(true, false, false, false).current(),
            AccessStep::AddTrip
        );
        // Local sharing does not count as an internet connection.
        assert_eq!(
            AccessGuide::new(true, true, true, false).current(),
            AccessStep::Connect
        );
        assert_eq!(
            AccessGuide::new(true, true, false, true).current(),
            AccessStep::ShareLink
        );
    }

    #[test]
    fn file_sizes_are_shown_in_readable_units() {
        assert_eq!(format_file_size("uk", 900), "900 Б");
        assert_eq!(format_file_size("en", 1536), "1.5 KB");
        assert_eq!(format_file_size("fr", 2 * 1024 * 1024), "2.0 Mo");
    }

    #[test]
    fn a_document_names_its_stop_instead_of_the_internal_code() {
        let points = [DashboardPoint {
            point_id: "51515151".to_owned(),
            sequence: 2,
            title: "Depot".to_owned(),
            completed: false,
            navigation: None,
        }];
        assert_eq!(point_label(&points, "51515151"), "2. Depot");
        assert_eq!(point_label(&points, "ffff"), "ffff");
    }

    #[test]
    fn figures_are_read_as_typed_and_empty_fields_stay_empty() {
        assert_eq!(
            parse_figures(" 1 512,5 ", "9:15"),
            Some((Some(1_512_500), Some(555)))
        );
        assert_eq!(parse_figures("", " "), Some((None, None)));
        assert_eq!(parse_figures("80", ""), Some((Some(80_000), None)));
        for (km, time) in [
            ("0", ""),
            ("-1", ""),
            ("abc", ""),
            ("", "9"),
            ("", "9:5"),
            ("", "9:60"),
            ("", "0:00"),
        ] {
            assert_eq!(parse_figures(km, time), None, "{km} {time}");
        }
    }

    #[test]
    fn coordinates_are_read_from_one_line() {
        for text in ["50.5, 30.25", "50.5,30.25", " 50.5  30.25 ", "50.5; 30.25"] {
            assert_eq!(parse_coordinates(text), Some((50.5, 30.25)), "{text}");
        }
        for text in [
            "",
            "50.5",
            "50,5 30,25",
            "91, 30",
            "50, 181",
            "a, b",
            "1 2 3",
        ] {
            assert_eq!(parse_coordinates(text), None, "{text}");
        }
    }
}
