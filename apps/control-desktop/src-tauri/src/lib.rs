#![forbid(unsafe_code)]

mod browser;
mod restore;

use cargo_dispatch_contracts::gpx::{GPX_FILE_LIMIT, read_gpx};
use cargo_dispatch_contracts::{
    TripNavigationTarget, TripPlanningBasis, TripPointKind, TripRoutePoint,
};
use cargo_dispatch_control_gateway_client::{ControlGatewayClient, GatewayRelayConfig};
use cargo_dispatch_control_ui_contracts::{ClosedTrip, RepeatTripInput, RepeatedTrip};
use cargo_dispatch_control_ui_contracts::{
    ControlUiStatus, CreateManualTripInput, DashboardActualContext, DashboardDispatchFigures,
    DashboardDocument, DashboardDocumentDirection, DashboardLocation, DashboardNavigation,
    DashboardPlanningBasis, DashboardPlanningCargo, DashboardPoint, DashboardRoadGeometry,
    DashboardRoadGeometryPoint, DashboardRoutingIdentity, DispatchFiguresInput, GatewayStatus,
    ListenerMode, ListenerStatus, OpenPackageInput, OpenedPackage, OperatorDocumentInput,
    PickedFile, RegisterTripInput, RemovePointInput, ReorderRouteInput, SaveDocumentInput,
    SavePointInput, SessionInput, SessionStatus, StartGatewayInput, StartLanInput, TripDashboard,
    UnopenedReason, UnopenedTrip, UpdateSessionMetadataInput,
};
use cargo_dispatch_control_web::RouteAuthor;
use cargo_dispatch_control_web::{
    ControlAccessMode, ControlBrowserState, DriverTripSnapshot, LoopbackControlServer,
    OperatorPoint, local_lan_addresses,
};
use cargo_dispatch_domain::{DocumentId, DriverEndpointId, PointId, TripId};
use cargo_dispatch_trip_files::{
    ActiveTripSessionMetadata, DamagedDocument, DocumentDirection, DocumentStoreDraft,
    ManualTripCreateDraft, TripFolder, discard_unfinished_close, package_header, verify_archive,
};
use std::{
    collections::BTreeMap,
    fs,
    net::{IpAddr, SocketAddr},
    path::{Path, PathBuf},
    sync::Mutex,
};
use tauri::{AppHandle, Manager, State, WebviewUrl, WebviewWindowBuilder};
use tauri_plugin_dialog::DialogExt;
use tokio::{
    sync::{Mutex as AsyncMutex, watch},
    task::JoinHandle,
};

#[derive(Debug, Clone)]
struct RegisteredSession {
    trip_id: String,
    token: String,
    operator_display_name: Option<String>,
    endpoint_id: Option<DriverEndpointId>,
    endpoint_label: Option<String>,
    vehicle_label: Option<String>,
    vehicle_type: Option<String>,
}

struct GatewayRelayTask {
    client: ControlGatewayClient,
    shutdown: watch::Sender<bool>,
    task: JoinHandle<()>,
    public_driver_url: String,
}

impl GatewayRelayTask {
    fn spawn(client: ControlGatewayClient, public_driver_url: String) -> Self {
        let (shutdown, shutdown_rx) = watch::channel(false);
        let runner = client.clone();
        let task = tokio::spawn(async move {
            let _ = runner.run_registered(shutdown_rx).await;
        });
        Self {
            client,
            shutdown,
            task,
            public_driver_url,
        }
    }

    async fn stop(self) {
        let _ = self.shutdown.send(true);
        let _ = self.client.unregister().await;
        self.task.abort();
    }
}

/// The connection of one trip with the Gateway and the public link of its driver.
fn prepare_relay(
    gateway_base_url: &str,
    local_control_base_url: &str,
    control_secret: &str,
    token: &str,
) -> Result<(ControlGatewayClient, String), String> {
    let config = GatewayRelayConfig::new(
        gateway_base_url,
        local_control_base_url,
        control_secret,
        token,
    )
    .map_err(|error| format!("Некоректні налаштування Gateway: {error}"))?;
    let client = ControlGatewayClient::new(config)
        .map_err(|error| format!("Не вдалося підготувати Gateway-клієнт: {error}"))?;
    let public_driver_url = client
        .config()
        .public_driver_url()
        .map_err(|error| format!("Не вдалося сформувати посилання водія через Gateway: {error}"))?
        .to_string();
    Ok((client, public_driver_url))
}

struct GatewayRelayRuntime {
    base_url: String,
    /// Kept only while the connection is on, for trips added later.
    control_secret: String,
    internal_server: LoopbackControlServer,
    relays: BTreeMap<String, GatewayRelayTask>,
}

struct DesktopControlService {
    browser: ControlBrowserState,
    server: AsyncMutex<Option<LoopbackControlServer>>,
    gateway: AsyncMutex<Option<GatewayRelayRuntime>>,
    sessions: Mutex<BTreeMap<String, RegisteredSession>>,
    /// Where connected trips are remembered; `None` keeps nothing.
    memory: Option<PathBuf>,
    memory_lock: Mutex<()>,
    /// Remembered trips that could not be opened.
    unopened: Mutex<Vec<UnopenedTrip>>,
}

impl Default for DesktopControlService {
    fn default() -> Self {
        Self {
            browser: ControlBrowserState::new(),
            server: AsyncMutex::new(None),
            gateway: AsyncMutex::new(None),
            sessions: Mutex::new(BTreeMap::new()),
            memory: None,
            memory_lock: Mutex::new(()),
            unopened: Mutex::new(Vec::new()),
        }
    }
}

fn driver_url(address: SocketAddr, token: &str) -> String {
    format!("http://{address}/driver/{token}")
}

/// `YYYY-MM-DD` of a moment in UTC (Howard Hinnant's civil-from-days).
fn utc_date(unix_seconds: u64) -> String {
    let days = unix_seconds / 86_400 + 719_468;
    let era = days / 146_097;
    let of_era = days % 146_097;
    let year_of_era = (of_era - of_era / 1460 + of_era / 36_524 - of_era / 146_096) / 365;
    let of_year = of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let march_based = (5 * of_year + 2) / 153;
    let day = of_year - (153 * march_based + 2) / 5 + 1;
    let month = if march_based < 10 {
        march_based + 3
    } else {
        march_based - 9
    };
    let year = year_of_era + era * 400 + u64::from(month <= 2);
    format!("{year:04}-{month:02}-{day:02}")
}

fn archive_trip_label(value: Option<&str>) -> String {
    let raw = value.unwrap_or("Рейс");
    let cleaned = raw
        .chars()
        .map(|ch| {
            if ch.is_control() || matches!(ch, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*')
            {
                ' '
            } else {
                ch
            }
        })
        .collect::<String>();
    let compact = cleaned.split_whitespace().collect::<Vec<_>>().join(" ");
    let trimmed = compact.trim_matches([' ', '.']);
    let short = trimmed.chars().take(80).collect::<String>();
    if short.is_empty() {
        "Рейс".to_owned()
    } else {
        short
    }
}

fn session_window_label(token: &str) -> String {
    let suffix = token
        .chars()
        .filter(|value| value.is_ascii_alphanumeric())
        .take(40)
        .collect::<String>();
    format!("trip-session-{suffix}")
}

fn parse_id_bytes(value: &str, label: &str) -> Result<[u8; 16], String> {
    if value.len() != 32 || !value.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err(format!("{label} має містити рівно 32 hex-символи"));
    }
    let mut bytes = [0_u8; 16];
    for (index, byte) in bytes.iter_mut().enumerate() {
        let start = index * 2;
        *byte = u8::from_str_radix(&value[start..start + 2], 16)
            .map_err(|_| format!("Некоректний {label}"))?;
    }
    Ok(bytes)
}

fn point_id(value: &str) -> Result<PointId, String> {
    PointId::from_bytes(parse_id_bytes(value, "код точки")?)
        .map_err(|error| format!("Некоректний код точки: {error:?}"))
}

fn document_id(value: &str) -> Result<DocumentId, String> {
    DocumentId::from_bytes(parse_id_bytes(value, "код документа")?)
        .map_err(|error| format!("Некоректний код документа: {error:?}"))
}

fn trip_id(value: &str) -> Result<TripId, String> {
    TripId::from_bytes(parse_id_bytes(value, "код рейсу")?)
        .map_err(|error| format!("Некоректний код рейсу: {error:?}"))
}

fn coordinate_e7(value: f64, max_abs: f64, label: &str) -> Result<i32, String> {
    if !value.is_finite() || value.abs() > max_abs {
        return Err(format!("Некоректна координата {label}"));
    }
    let scaled = (value * 10_000_000.0).round();
    if scaled < f64::from(i32::MIN) || scaled > f64::from(i32::MAX) {
        return Err(format!("Координата {label} поза допустимим діапазоном"));
    }
    Ok(scaled as i32)
}

fn driver_endpoint_id(value: &str) -> Result<DriverEndpointId, String> {
    DriverEndpointId::from_bytes(parse_id_bytes(value, "код пристрою водія")?)
        .map_err(|error| format!("Некоректний код пристрою водія: {error:?}"))
}

fn valid_session_token(token: &str) -> bool {
    (16..=128).contains(&token.len())
        && token
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
}

fn id_hex(bytes: [u8; 16]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn optional_text(value: Option<String>) -> Option<String> {
    value.and_then(|value| {
        let trimmed = value.trim();
        (!trimmed.is_empty()).then(|| trimmed.to_owned())
    })
}

fn session_display_name(session: &RegisteredSession) -> String {
    session
        .operator_display_name
        .clone()
        .or_else(|| session.vehicle_label.clone())
        .or_else(|| session.endpoint_label.clone())
        .unwrap_or_else(|| format!("trip-{}", &session.trip_id[..8.min(session.trip_id.len())]))
}

fn mime_for_path(path: &Path) -> String {
    match path
        .extension()
        .and_then(|value| value.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase()
        .as_str()
    {
        "pdf" => "application/pdf",
        "jpg" | "jpeg" => "image/jpeg",
        "png" => "image/png",
        "webp" => "image/webp",
        "heic" => "image/heic",
        "mp4" => "video/mp4",
        "mov" => "video/quicktime",
        "mkv" => "video/x-matroska",
        "webm" => "video/webm",
        "txt" => "text/plain",
        _ => "application/octet-stream",
    }
    .to_owned()
}

fn dashboard(
    snapshot: DriverTripSnapshot,
    planning_basis: Option<TripPlanningBasis>,
    actual_context: ActiveTripSessionMetadata,
) -> Result<TripDashboard, String> {
    let documents = snapshot
        .documents
        .into_iter()
        .map(|document| {
            let direction = match document.direction.as_str() {
                "from_operator" => DashboardDocumentDirection::FromOperator,
                "from_driver" => DashboardDocumentDirection::FromDriver,
                other => return Err(format!("Невідомий напрямок документа: {other}")),
            };
            Ok(DashboardDocument {
                document_id: document.document_id,
                direction,
                original_name: document.original_name,
                mime_type: document.mime_type,
                size: document.size,
                point_id: document.point_id,
            })
        })
        .collect::<Result<Vec<_>, String>>()?;

    Ok(TripDashboard {
        dispatch_figures: None,
        order_changed_by: None,
        trip_id: snapshot.trip_id,
        trip_version: snapshot.trip_version,
        local_route_revision: snapshot.local_route_revision,
        planning_basis: planning_basis.map(|basis| DashboardPlanningBasis {
            vehicle_type: basis.vehicle_type,
            route_estimate: basis.route_estimate.map(|estimate| {
                cargo_dispatch_control_ui_contracts::DashboardRouteEstimate {
                    distance_m: estimate.distance.map(|distance| distance.meters),
                    distance_typed: estimate.distance.is_some_and(|distance| {
                        distance.source == cargo_dispatch_contracts::PlannedDistanceSource::Operator
                    }),
                    drive_minutes: estimate.drive_minutes,
                }
            }),
            cargos: basis
                .cargos
                .into_iter()
                .map(|cargo| DashboardPlanningCargo {
                    cargo_id: id_hex(cargo.cargo_id.as_bytes()),
                    title: cargo.title,
                    weight_kg: cargo.weight_kg,
                    pallets: cargo.pallets,
                    pickup_point_id: cargo.pickup_point_id.map(|point| id_hex(point.as_bytes())),
                    unload_point_id: cargo.unload_point_id.map(|point| id_hex(point.as_bytes())),
                })
                .collect(),
        }),
        actual_context: DashboardActualContext {
            display_name: actual_context.display_name,
            endpoint_id: actual_context
                .endpoint_id
                .map(|endpoint| id_hex(endpoint.as_bytes())),
            endpoint_label: actual_context.endpoint_label,
            vehicle_label: actual_context.vehicle_label,
            vehicle_type: actual_context.vehicle_type,
        },
        points: snapshot
            .points
            .into_iter()
            .map(|point| DashboardPoint {
                point_id: point.point_id,
                sequence: point.sequence,
                title: point.title,
                completed: point.completed,
                completed_at_unix_ms: point.completed_at_unix_ms,
                navigation: point.navigation.map(|navigation| DashboardNavigation {
                    latitude: navigation.latitude,
                    longitude: navigation.longitude,
                    address: navigation.address,
                }),
            })
            .collect(),
        road_geometry: snapshot
            .road_geometry
            .map(|geometry| DashboardRoadGeometry {
                routing: DashboardRoutingIdentity {
                    engine: geometry.routing.engine,
                    engine_version: geometry.routing.engine_version,
                    map_dataset_id: geometry.routing.map_dataset_id,
                    profile_fingerprint: geometry.routing.profile_fingerprint,
                },
                points: geometry
                    .points
                    .into_iter()
                    .map(|point| DashboardRoadGeometryPoint {
                        latitude: point.latitude,
                        longitude: point.longitude,
                    })
                    .collect(),
            }),
        documents,
        latest_location: snapshot.latest_location.map(|location| DashboardLocation {
            latitude: location.latitude,
            longitude: location.longitude,
            accuracy_m: location.accuracy_m,
            observed_at_unix_ms: location.observed_at_unix_ms,
        }),
    })
}

impl DesktopControlService {
    async fn ensure_session_available(
        &self,
        token: &str,
        trip_id_text: Option<&str>,
    ) -> Result<(), String> {
        if !valid_session_token(token) {
            return Err(
                "Код сесії має містити 16–128 латинських літер, цифр, '-' або '_'".to_owned(),
            );
        }
        let sessions = self
            .sessions
            .lock()
            .map_err(|_| "Список сесій тимчасово недоступний".to_owned())?;
        if sessions.contains_key(token) {
            return Err("Цей код сесії вже підключений".to_owned());
        }
        if let Some(trip_id_text) = trip_id_text
            && sessions
                .values()
                .any(|session| session.trip_id == trip_id_text)
        {
            return Err("Цей рейс уже зареєстрований у Control".to_owned());
        }
        Ok(())
    }

    async fn create_manual_trip(
        &self,
        input: CreateManualTripInput,
    ) -> Result<ControlUiStatus, String> {
        let folder_path = PathBuf::from(input.folder_path.trim());
        if folder_path.as_os_str().is_empty() {
            return Err("Потрібно вказати папку нового рейсу".to_owned());
        }
        if input.points.is_empty() {
            return Err("Додайте хоча б одну точку рейсу".to_owned());
        }
        let parsed_trip_id = trip_id(input.trip_id.trim())?;
        let token = input.token.trim().to_owned();
        let trip_id_text = id_hex(parsed_trip_id.as_bytes());
        self.ensure_session_available(&token, Some(&trip_id_text))
            .await?;
        let route_points = input
            .points
            .into_iter()
            .enumerate()
            .map(|(index, point)| {
                let title = point.title.trim();
                if title.is_empty() {
                    return Err("Кожна точка рейсу повинна мати назву".to_owned());
                }
                let sequence =
                    u32::try_from(index + 1).map_err(|_| "Забагато точок у рейсі".to_owned())?;
                Ok(TripRoutePoint {
                    point_id: point_id(point.point_id.trim())?,
                    sequence,
                    kind: TripPointKind::Custom("manual".to_owned()),
                    title: title.to_owned(),
                    navigation: Some(TripNavigationTarget {
                        latitude_e7: coordinate_e7(point.latitude, 90.0, "широти")?,
                        longitude_e7: coordinate_e7(point.longitude, 180.0, "довготи")?,
                        address: optional_text(point.address),
                    }),
                })
            })
            .collect::<Result<Vec<_>, String>>()?;
        let display_name = optional_text(input.display_name);
        let create_path = folder_path.clone();
        tokio::task::spawn_blocking(move || -> Result<(), String> {
            let mut folder = TripFolder::create_manual(
                &create_path,
                ManualTripCreateDraft {
                    trip_id: parsed_trip_id,
                    route_points,
                    planning_basis: None,
                },
            )
            .map_err(|error| format!("Не вдалося створити папку рейсу: {error}"))?;
            if display_name.is_some() {
                folder
                    .set_session_metadata(ActiveTripSessionMetadata {
                        display_name,
                        ..ActiveTripSessionMetadata::default()
                    })
                    .map_err(|error| format!("Не вдалося зберегти назву рейсу: {error}"))?;
            }
            Ok(())
        })
        .await
        .map_err(|error| format!("Не вдалося виконати створення рейсу: {error}"))??;

        self.register_trip(RegisterTripInput {
            folder_path: folder_path.to_string_lossy().into_owned(),
            token,
        })
        .await
    }

    /// Opens a package saved by Planner. A connected trip takes it as its new
    /// version; otherwise the trip folder is made beside the package and
    /// connected with `token`.
    async fn open_package(&self, package: PathBuf, token: String) -> Result<OpenedPackage, String> {
        let read = package.clone();
        let header = tokio::task::spawn_blocking(move || package_header(&read))
            .await
            .map_err(|error| format!("Не вдалося виконати читання пакета: {error}"))?
            .map_err(|error| format!("Не вдалося прочитати пакет: {error}"))?;
        let trip_id_text = id_hex(header.trip_id.as_bytes());
        let incoming = header.trip_version.get();
        let connected = self
            .sessions
            .lock()
            .map_err(|_| "Список сесій тимчасово недоступний".to_owned())?
            .values()
            .find(|session| session.trip_id == trip_id_text)
            .map(|session| session.token.clone());

        if let Some(open) = connected {
            let current = self
                .browser
                .session_snapshot(&open)
                .map_err(|error| format!("Не вдалося прочитати рейс: {error}"))?;
            if incoming < current.trip_version {
                return Err("Не підходить версія пакета: у Control уже новіша".to_owned());
            }
            let browser = self.browser.clone();
            let link = open.clone();
            tokio::task::spawn_blocking(move || browser.apply_package(&link, &package))
                .await
                .map_err(|error| format!("Не вдалося виконати читання пакета: {error}"))?
                .map_err(|error| {
                    if error.to_string().contains("LocalEditsRequireReview") {
                        "Пакет не застосовано: маршрут цього рейсу вже змінено в Control".to_owned()
                    } else {
                        format!("Не вдалося застосувати пакет: {error}")
                    }
                })?;
            return Ok(OpenedPackage {
                status: self.status().await?,
                token: open,
                folder: None,
            });
        }

        let token = token.trim().to_owned();
        self.ensure_session_available(&token, Some(&trip_id_text))
            .await?;
        let folder = package
            .parent()
            .unwrap_or(Path::new("."))
            .join(format!("cargo-trip-{trip_id_text}"));
        let target = folder.clone();
        tokio::task::spawn_blocking(move || -> Result<(), String> {
            let existed = target.exists();
            let held = TripFolder::open_detected(&target)
                .ok()
                .map(|trip| trip.state().current_version.get());
            if held.is_some_and(|held| incoming < held) {
                return Err("Не підходить версія пакета: у Control уже новіша".to_owned());
            }
            if held.is_none() && incoming != 1 {
                return Err("Не підходить версія пакета: спершу відкрийте версію 1".to_owned());
            }
            if let Err(error) = TripFolder::import(&target, &package) {
                if !existed {
                    // Only an empty folder made just now can be removed this way.
                    let _ = fs::remove_dir(&target);
                }
                return Err(format!("Не вдалося застосувати пакет: {error}"));
            }
            Ok(())
        })
        .await
        .map_err(|error| format!("Не вдалося виконати читання пакета: {error}"))??;

        let folder_path = folder.to_string_lossy().into_owned();
        let status = self
            .register_trip(RegisterTripInput {
                folder_path: folder_path.clone(),
                token: token.clone(),
            })
            .await?;
        Ok(OpenedPackage {
            status,
            token,
            folder: Some(folder_path),
        })
    }

    async fn register_trip(&self, input: RegisterTripInput) -> Result<ControlUiStatus, String> {
        let token = input.token.trim().to_owned();
        let folder_path = PathBuf::from(input.folder_path.trim());
        if folder_path.as_os_str().is_empty() {
            return Err("Потрібно вказати папку рейсу".to_owned());
        }
        self.ensure_session_available(&token, None).await?;

        if folder_path
            .join("reports")
            .join("execution_summary.json")
            .is_file()
        {
            return Err(
                "Це завершений рейс. Для повторного замовлення використайте «Повторити завершений рейс»."
                    .to_owned(),
            );
        }
        let folder = tokio::task::spawn_blocking(move || TripFolder::open_detected(&folder_path))
            .await
            .map_err(|error| format!("Не вдалося відкрити задачу читання рейсу: {error}"))?
            .map_err(|error| format!("Не вдалося відкрити папку рейсу: {error}"))?;
        let persisted_metadata = folder.session_metadata().clone();
        let trip_id_text = folder
            .trip_id()
            .as_bytes()
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect::<String>();

        self.ensure_session_available(&token, Some(&trip_id_text))
            .await?;

        self.browser
            .register_trip(token.clone(), folder)
            .map_err(|error| format!("Не вдалося підключити рейс до сторінки водія: {error:?}"))?;

        self.sessions
            .lock()
            .map_err(|_| "Список сесій тимчасово недоступний".to_owned())?
            .insert(
                token.clone(),
                RegisteredSession {
                    trip_id: trip_id_text,
                    token: token.clone(),
                    operator_display_name: persisted_metadata.display_name,
                    endpoint_id: persisted_metadata.endpoint_id,
                    endpoint_label: persisted_metadata.endpoint_label,
                    vehicle_label: persisted_metadata.vehicle_label,
                    vehicle_type: persisted_metadata.vehicle_type,
                },
            );
        self.relay_added_trip(&token).await?;

        self.status().await
    }

    /// Gives a trip added while the Gateway is on its public link. Registration
    /// is left to the relay itself: it repeats after a lost connection.
    async fn relay_added_trip(&self, token: &str) -> Result<(), String> {
        let mut gateway = self.gateway.lock().await;
        let Some(gateway) = gateway.as_mut() else {
            return Ok(());
        };
        if gateway.relays.contains_key(token) {
            return Ok(());
        }
        let (client, public_driver_url) = prepare_relay(
            &gateway.base_url,
            &format!("http://{}", gateway.internal_server.address()),
            &gateway.control_secret,
            token,
        )?;
        gateway.relays.insert(
            token.to_owned(),
            GatewayRelayTask::spawn(client, public_driver_url),
        );
        Ok(())
    }

    /// Closes one trip; points that were not completed stay so in its summary.
    async fn close_trip(&self, input: SessionInput) -> Result<ClosedTrip, String> {
        let token = input.token.trim().to_owned();
        let (trip_id_text, display_name) = self
            .sessions
            .lock()
            .map_err(|_| "Список сесій тимчасово недоступний".to_owned())?
            .get(&token)
            .map(|session| {
                (
                    session.trip_id.clone(),
                    session.operator_display_name.clone(),
                )
            })
            .ok_or_else(|| "Сесію не знайдено".to_owned())?;
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_err(|error| format!("Не вдалося відкрити чи перенести вибрану папку: {error}"))?;
        let completed_at = u64::try_from(now.as_millis()).unwrap_or(u64::MAX);
        let archive_name = format!(
            "{} - {} - {}",
            utc_date(now.as_secs()),
            archive_trip_label(display_name.as_deref()),
            &trip_id_text[..8.min(trip_id_text.len())]
        );
        let browser = self.browser.clone();
        let link = token.clone();
        let folder = tokio::task::spawn_blocking(move || {
            // A driver who is online asks for the trip every few seconds; such a
            // short request only delays the closing.
            let mut attempts = 0;
            loop {
                match browser.close_session(&link, &archive_name, completed_at) {
                    Err(error)
                        if error.kind() == std::io::ErrorKind::WouldBlock && attempts < 50 =>
                    {
                        attempts += 1;
                        std::thread::sleep(std::time::Duration::from_millis(100));
                    }
                    result => break result,
                }
            }
        })
        .await
        .map_err(|error| format!("Не вдалося відкрити чи перенести вибрану папку: {error}"))?
        .map_err(|error| {
            format!("Не вдалося закрити рейс і відкрити архів, вибрану папку: {error}")
        })?;
        self.sessions
            .lock()
            .map_err(|_| "Список сесій тимчасово недоступний".to_owned())?
            .remove(&token);
        let relay = self
            .gateway
            .lock()
            .await
            .as_mut()
            .and_then(|gateway| gateway.relays.remove(&token));
        if let Some(relay) = relay {
            relay.stop().await;
        }
        self.forget_session(&token)?;
        Ok(ClosedTrip {
            status: self.status().await?,
            folder: folder.to_string_lossy().into_owned(),
        })
    }

    async fn repeat_archived_trip(&self, input: RepeatTripInput) -> Result<RepeatedTrip, String> {
        let archive = PathBuf::from(input.archive_folder.trim());
        if archive.as_os_str().is_empty() {
            return Err("Потрібно вибрати папку завершеного рейсу".to_owned());
        }
        let token = input.token.trim().to_owned();
        let new_trip = trip_id(input.trip_id.trim())?;
        let new_trip_text = id_hex(new_trip.as_bytes());
        self.ensure_session_available(&token, Some(&new_trip_text))
            .await?;

        let archive_for_task = archive.clone();
        let destination = tokio::task::spawn_blocking(move || -> Result<PathBuf, String> {
            let source = TripFolder::open_detected(&archive_for_task)
                .map_err(|error| format!("Не вдалося відкрити завершений рейс: {error}"))?;
            verify_archive(&archive_for_task, source.trip_id()).map_err(|error| {
                format!("Папка не є цілісним архівом завершеного рейсу: {error}")
            })?;

            let active_root = archive_for_task
                .parent()
                .and_then(Path::parent)
                .ok_or_else(|| {
                    "Не вдалося визначити папку для нового активного рейсу".to_owned()
                })?;
            let destination = active_root.join(format!("cargo-trip-{new_trip_text}"));
            if destination
                .try_exists()
                .map_err(|error| error.to_string())?
            {
                return Err("Папка нового рейсу вже існує".to_owned());
            }

            let source_state = source.state();
            // A stop the dispatcher removed is no longer the place of a cargo.
            let planning_basis = source.planning_basis().cloned().map(|mut basis| {
                let gone =
                    |id: &PointId| !source_state.route_points.iter().any(|p| p.point_id == *id);
                for cargo in &mut basis.cargos {
                    cargo.pickup_point_id = cargo.pickup_point_id.filter(|id| !gone(id));
                    cargo.unload_point_id = cargo.unload_point_id.filter(|id| !gone(id));
                }
                basis
            });
            let mut repeated = TripFolder::create_manual(
                &destination,
                ManualTripCreateDraft {
                    trip_id: new_trip,
                    route_points: source_state.route_points,
                    planning_basis,
                },
            )
            .map_err(|error| format!("Не вдалося створити повторний рейс: {error}"))?;

            let display_name = source
                .session_metadata()
                .display_name
                .as_deref()
                .map(|value| {
                    let name = value.strip_prefix("Повтор: ").unwrap_or(value);
                    // A trip name takes at most 128 characters.
                    format!("Повтор: {name}").chars().take(128).collect()
                })
                .or_else(|| Some("Повторний рейс".to_owned()));
            repeated
                .set_session_metadata(ActiveTripSessionMetadata {
                    display_name,
                    ..ActiveTripSessionMetadata::default()
                })
                .map_err(|error| format!("Не вдалося зберегти назву повторного рейсу: {error}"))?;
            Ok(destination)
        })
        .await
        .map_err(|error| format!("Не вдалося виконати створення повторного рейсу: {error}"))??;

        let folder = destination.to_string_lossy().into_owned();
        let status = self
            .register_trip(RegisterTripInput {
                folder_path: folder.clone(),
                token: token.clone(),
            })
            .await?;
        self.remember_session(&token, &folder)?;
        Ok(RepeatedTrip {
            status,
            token,
            folder,
        })
    }

    async fn start_loopback(&self) -> Result<ControlUiStatus, String> {
        let mut server = self.server.lock().await;
        if server.is_some() {
            return Err("Зв'язок з водіями вже увімкнено".to_owned());
        }
        let started = LoopbackControlServer::start(self.browser.clone())
            .await
            .map_err(|error| {
                format!("Не вдалося увімкнути зв'язок на цьому комп'ютері: {error}")
            })?;
        *server = Some(started);
        drop(server);
        self.status().await
    }

    async fn start_lan(&self, input: StartLanInput) -> Result<ControlUiStatus, String> {
        let ip: IpAddr = input
            .ip
            .trim()
            .parse()
            .map_err(|_| "Некоректна LAN-адреса".to_owned())?;
        let address = SocketAddr::new(ip, input.port);

        let mut server = self.server.lock().await;
        if server.is_some() {
            return Err("Зв'язок з водіями вже увімкнено; спочатку вимкніть його".to_owned());
        }
        let started = LoopbackControlServer::start_lan(self.browser.clone(), address)
            .await
            .map_err(|error| format!("Не вдалося увімкнути зв'язок у локальній мережі: {error}"))?;
        *server = Some(started);
        drop(server);
        self.status().await
    }

    async fn stop(&self) -> Result<ControlUiStatus, String> {
        let current = self.server.lock().await.take();
        if let Some(server) = current {
            server
                .shutdown()
                .await
                .map_err(|error| format!("Не вдалося вимкнути зв'язок з водіями: {error}"))?;
        }
        self.status().await
    }

    async fn start_gateway(&self, input: StartGatewayInput) -> Result<ControlUiStatus, String> {
        let gateway_base_url = input.gateway_base_url.trim().to_owned();
        if gateway_base_url.is_empty() {
            return Err("Потрібно вказати HTTPS-адресу Gateway.".to_owned());
        }

        // Held until the end, so a trip added meanwhile is not left out.
        let mut gateway = self.gateway.lock().await;
        if gateway.is_some() {
            return Err("Публічна Gateway-трансляція вже запущена.".to_owned());
        }

        let session_tokens = self
            .sessions
            .lock()
            .map_err(|_| "Список сесій тимчасово недоступний".to_owned())?
            .values()
            .map(|session| session.token.clone())
            .collect::<Vec<_>>();
        if session_tokens.is_empty() {
            return Err("Спочатку підключіть хоча б один рейс.".to_owned());
        }

        let internal_server = LoopbackControlServer::start(self.browser.clone())
            .await
            .map_err(|error| {
                format!("Не вдалося підготувати зв'язок Control із Gateway: {error}")
            })?;
        let local_control_base_url = format!("http://{}", internal_server.address());

        let mut prepared: Vec<(String, ControlGatewayClient, String)> = Vec::new();
        for token in session_tokens {
            let relay = match prepare_relay(
                &gateway_base_url,
                &local_control_base_url,
                &input.control_secret,
                &token,
            ) {
                Ok((client, url)) => match client.register().await {
                    Ok(()) => Ok((client, url)),
                    Err(error) => Err(format!("Gateway не прийняв рейс: {error}")),
                },
                Err(error) => Err(error),
            };
            let (client, public_driver_url) = match relay {
                Ok(relay) => relay,
                Err(error) => {
                    for (_, client, _) in &prepared {
                        let _ = client.unregister().await;
                    }
                    let _ = internal_server.shutdown().await;
                    return Err(error);
                }
            };
            prepared.push((token, client, public_driver_url));
        }

        let base_url = prepared
            .first()
            .map(|(_, client, _)| client.config().gateway_base_url().to_string())
            .unwrap_or(gateway_base_url);

        let mut relays = BTreeMap::new();
        for (token, client, public_driver_url) in prepared {
            relays.insert(token, GatewayRelayTask::spawn(client, public_driver_url));
        }

        *gateway = Some(GatewayRelayRuntime {
            base_url,
            control_secret: input.control_secret,
            internal_server,
            relays,
        });
        drop(gateway);
        self.status().await
    }

    async fn stop_gateway(&self) -> Result<ControlUiStatus, String> {
        let current = self.gateway.lock().await.take();
        if let Some(gateway) = current {
            for relay in gateway.relays.into_values() {
                relay.stop().await;
            }
            gateway
                .internal_server
                .shutdown()
                .await
                .map_err(|error| format!("Не вдалося завершити зв'язок із Gateway: {error}"))?;
        }
        self.status().await
    }

    async fn status(&self) -> Result<ControlUiStatus, String> {
        let (listener, address) = {
            let server = self.server.lock().await;
            match server.as_ref() {
                Some(server) => {
                    let info = server.info();
                    (
                        Some(ListenerStatus {
                            mode: match info.mode {
                                ControlAccessMode::Loopback => ListenerMode::Loopback,
                                ControlAccessMode::Lan => ListenerMode::Lan,
                            },
                            address: info.address.to_string(),
                        }),
                        Some(server.address()),
                    )
                }
                None => (None, None),
            }
        };

        let (gateway_status, public_driver_urls) = {
            let gateway = self.gateway.lock().await;
            match gateway.as_ref() {
                Some(gateway) => {
                    let active_sessions = gateway
                        .relays
                        .values()
                        .filter(|relay| !relay.task.is_finished())
                        .count();
                    let urls = gateway
                        .relays
                        .iter()
                        .map(|(token, relay)| (token.clone(), relay.public_driver_url.clone()))
                        .collect::<BTreeMap<_, _>>();
                    (
                        Some(GatewayStatus {
                            base_url: gateway.base_url.clone(),
                            active_sessions,
                            total_sessions: gateway.relays.len(),
                        }),
                        urls,
                    )
                }
                None => (None, BTreeMap::new()),
            }
        };

        let sessions = self
            .sessions
            .lock()
            .map_err(|_| "Список сесій тимчасово недоступний".to_owned())?
            .values()
            .map(|session| {
                Ok(SessionStatus {
                    trip_id: session.trip_id.clone(),
                    token: session.token.clone(),
                    display_name: session_display_name(session),
                    endpoint_id: session.endpoint_id.map(|id| id_hex(id.as_bytes())),
                    endpoint_label: session.endpoint_label.clone(),
                    vehicle_label: session.vehicle_label.clone(),
                    vehicle_type: session.vehicle_type.clone(),
                    driver_url: address.map(|address| driver_url(address, &session.token)),
                    public_driver_url: public_driver_urls.get(&session.token).cloned(),
                })
            })
            .collect::<Result<Vec<_>, String>>()?;

        Ok(ControlUiStatus {
            listener,
            gateway: gateway_status,
            sessions,
            unopened: self
                .unopened
                .lock()
                .map_err(|_| "Список сесій тимчасово недоступний".to_owned())?
                .clone(),
        })
    }

    async fn update_session_metadata(
        &self,
        input: UpdateSessionMetadataInput,
    ) -> Result<ControlUiStatus, String> {
        let endpoint_id = input
            .endpoint_id
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(driver_endpoint_id)
            .transpose()?;
        let operator_display_name = {
            let value = input.display_name.trim();
            (!value.is_empty()).then(|| value.to_owned())
        };
        let endpoint_label = optional_text(input.endpoint_label);
        let vehicle_label = optional_text(input.vehicle_label);
        let vehicle_type = optional_text(input.vehicle_type);
        let token = input.token.trim().to_owned();

        self.browser
            .set_session_metadata(
                &token,
                ActiveTripSessionMetadata {
                    display_name: operator_display_name.clone(),
                    endpoint_id,
                    endpoint_label: endpoint_label.clone(),
                    vehicle_label: vehicle_label.clone(),
                    vehicle_type: vehicle_type.clone(),
                },
            )
            .map_err(|error| format!("Не вдалося зберегти дані сесії: {error}"))?;

        {
            let mut sessions = self
                .sessions
                .lock()
                .map_err(|_| "Список сесій тимчасово недоступний".to_owned())?;
            let session = sessions
                .get_mut(&token)
                .ok_or_else(|| "Сесію не знайдено".to_owned())?;
            session.operator_display_name = operator_display_name;
            session.endpoint_id = endpoint_id;
            session.endpoint_label = endpoint_label;
            session.vehicle_label = vehicle_label;
            session.vehicle_type = vehicle_type;
        }
        self.status().await
    }

    fn session_window_details(&self, token: &str) -> Result<(String, String), String> {
        let sessions = self
            .sessions
            .lock()
            .map_err(|_| "Список сесій тимчасово недоступний".to_owned())?;
        let session = sessions
            .get(token)
            .ok_or_else(|| "Сесію не знайдено".to_owned())?;
        Ok((session_display_name(session), session.token.clone()))
    }

    fn dashboard_from_snapshot(
        &self,
        token: &str,
        snapshot: DriverTripSnapshot,
    ) -> Result<TripDashboard, String> {
        let planning_basis = self
            .browser
            .session_planning_basis(token)
            .map_err(|error| format!("Не вдалося прочитати планову основу рейсу: {error}"))?;
        let actual_context = self
            .browser
            .session_metadata(token)
            .map_err(|error| format!("Не вдалося прочитати фактичний контекст рейсу: {error}"))?;
        let figures = self
            .browser
            .session_dispatch_figures(token)
            .map_err(|error| format!("Не вдалося прочитати кілометри й час рейсу: {error}"))?;
        let mut view = dashboard(snapshot, planning_basis, actual_context)?;
        view.order_changed_by = self
            .browser
            .session_order_author(token)
            .map_err(|error| format!("Не вдалося прочитати рейс: {error}"))?
            .map(|author| match author {
                RouteAuthor::Driver => "driver".to_owned(),
                RouteAuthor::Dispatcher => "dispatcher".to_owned(),
            });
        view.dispatch_figures = figures.map(|figures| DashboardDispatchFigures {
            distance_m: figures.distance_m,
            drive_minutes: figures.drive_minutes,
            order_changed: figures.route_revision != view.local_route_revision,
        });
        Ok(view)
    }

    fn dashboard(&self, token: &str) -> Result<TripDashboard, String> {
        let snapshot = self
            .browser
            .session_snapshot(token)
            .map_err(|error| format!("Не вдалося прочитати рейс: {error}"))?;
        self.dashboard_from_snapshot(token, snapshot)
    }

    async fn reorder_route(&self, input: ReorderRouteInput) -> Result<TripDashboard, String> {
        let order = input
            .open_point_ids
            .iter()
            .map(|value| point_id(value))
            .collect::<Result<Vec<_>, _>>()?;
        let snapshot = self
            .browser
            .reorder_session_route_by_operator(&input.token, input.based_on_revision, &order)
            .map_err(|error| format!("Control не прийняв нову черговість: {error}"))?;
        self.dashboard_from_snapshot(&input.token, snapshot)
    }

    fn set_figures(&self, input: DispatchFiguresInput) -> Result<TripDashboard, String> {
        let figures = (input.distance_m.is_some() || input.drive_minutes.is_some()).then_some(
            cargo_dispatch_trip_files::DispatchFigures {
                distance_m: input.distance_m,
                drive_minutes: input.drive_minutes,
                route_revision: input.based_on_revision,
            },
        );
        let snapshot = self
            .browser
            .set_session_dispatch_figures(&input.token, input.based_on_version, figures)
            .map_err(|error| {
                if error.to_string() == "stale plan version" {
                    "Рейс отримав нову версію плану. Перегляньте її й внесіть значення ще раз."
                        .to_owned()
                } else {
                    format!("Control не зберіг кілометри й час: {error}")
                }
            })?;
        self.dashboard_from_snapshot(&input.token, snapshot)
    }

    async fn save_point(&self, input: SavePointInput) -> Result<TripDashboard, String> {
        let title = input.title.trim().to_owned();
        if title.is_empty() {
            return Err("Кожна точка рейсу повинна мати назву".to_owned());
        }
        let address = optional_text(input.address);
        let navigation = match input.coordinates {
            Some((latitude, longitude)) => Some(TripNavigationTarget {
                latitude_e7: coordinate_e7(latitude, 90.0, "широти")?,
                longitude_e7: coordinate_e7(longitude, 180.0, "довготи")?,
                address,
            }),
            None if input.is_new || address.is_some() => {
                return Err("Некоректна точка: потрібні координати".to_owned());
            }
            None => None,
        };
        let snapshot = self
            .browser
            .save_session_point(
                &input.token,
                input.based_on_version,
                OperatorPoint {
                    point_id: point_id(input.point_id.trim())?,
                    is_new: input.is_new,
                    title,
                    navigation,
                },
            )
            .map_err(|error| match error.to_string().as_str() {
                "stale plan version" => {
                    "Рейс отримав нову версію плану. Перегляньте її й внесіть значення ще раз."
                        .to_owned()
                }
                "completed point" => "Виконану точку не можна змінити.".to_owned(),
                _ => format!("Control не зберіг точку: {error}"),
            })?;
        self.dashboard_from_snapshot(&input.token, snapshot)
    }

    fn remove_point(&self, input: RemovePointInput) -> Result<TripDashboard, String> {
        let snapshot = self
            .browser
            .remove_session_point(
                &input.token,
                input.based_on_version,
                point_id(input.point_id.trim())?,
            )
            .map_err(|error| match error.to_string().as_str() {
                "stale plan version" => {
                    "Рейс отримав нову версію плану. Перегляньте її й внесіть значення ще раз."
                        .to_owned()
                }
                "completed point" => "Виконану точку не можна змінити.".to_owned(),
                _ => format!("Control не зберіг точку: {error}"),
            })?;
        self.dashboard_from_snapshot(&input.token, snapshot)
    }

    /// Takes the road line and the kilometres of a GPX file for a live trip.
    fn load_route_line(&self, token: &str, file: &Path) -> Result<TripDashboard, String> {
        let failed = |reason: String| format!("Не вдалося прочитати файл маршруту: {reason}");
        let size = fs::metadata(file)
            .map_err(|error| failed(error.to_string()))?
            .len();
        if size > GPX_FILE_LIMIT as u64 {
            return Err(failed("the file is larger than 16 MB".to_owned()));
        }
        let text = fs::read_to_string(file).map_err(|error| failed(error.to_string()))?;
        let read = read_gpx(&text).map_err(|error| failed(error.to_string()))?;
        let snapshot = self
            .browser
            .set_session_route_line(token, &read.geometry, read.distance_m)
            .map_err(|error| format!("Control не зберіг лінію дороги: {error}"))?;
        self.dashboard_from_snapshot(token, snapshot)
    }

    async fn add_operator_document(
        &self,
        input: OperatorDocumentInput,
    ) -> Result<TripDashboard, String> {
        let id = document_id(&input.document_id)?;
        let point = input.point_id.as_deref().map(point_id).transpose()?;
        let source = PathBuf::from(&input.source_path);
        if !source.is_file() {
            return Err("Вибраний файл більше недоступний".to_owned());
        }
        let mime_type = if input.mime_type.trim().is_empty() {
            mime_for_path(&source)
        } else {
            input.mime_type
        };
        let draft = DocumentStoreDraft {
            document_id: id,
            direction: DocumentDirection::FromOperator,
            original_name: input.original_name,
            mime_type,
            created_at_unix_ms: input.created_at_unix_ms,
            point_id: point,
        };
        let browser = self.browser.clone();
        let token = input.token;
        let dashboard_token = token.clone();
        let snapshot = tokio::task::spawn_blocking(move || {
            browser.store_operator_document(&token, draft, &source)
        })
        .await
        .map_err(|error| format!("Не вдалося виконати файлову операцію: {error}"))?
        .map_err(|error| format!("Control не прийняв файл: {error}"))?;
        self.dashboard_from_snapshot(&dashboard_token, snapshot)
    }

    fn verified_document(
        &self,
        input: &SaveDocumentInput,
    ) -> Result<(cargo_dispatch_trip_files::StoredDocument, PathBuf), String> {
        let id = document_id(&input.document_id)?;
        self.browser
            .verified_session_document_path(&input.token, id)
            .map_err(|error| format!("Не вдалося перевірити файл рейсу: {error}"))
    }
}

/// `None` when the dispatcher closed the dialog.
#[tauri::command]
async fn open_planner_package(
    app: AppHandle,
    input: OpenPackageInput,
    state: State<'_, DesktopControlService>,
) -> Result<Option<OpenedPackage>, String> {
    let picked = tokio::task::spawn_blocking(move || {
        app.dialog()
            .file()
            .add_filter("ZIP", &["zip"])
            .blocking_pick_file()
            .map(|value| {
                value
                    .into_path()
                    .map_err(|error| format!("Не вдалося прочитати вибраний пакет: {error}"))
            })
            .transpose()
    })
    .await
    .map_err(|error| format!("Не вдалося відкрити вибір пакета: {error}"))??;
    let Some(package) = picked else {
        return Ok(None);
    };
    let opened = state.open_package(package, input.token).await?;
    if let Some(folder) = &opened.folder {
        state.remember_session(&opened.token, folder)?;
    }
    Ok(Some(opened))
}

/// Asks for a GPX file; `None` when the dispatcher closes the dialog.
#[tauri::command]
async fn load_trip_line(
    app: AppHandle,
    input: SessionInput,
    state: State<'_, DesktopControlService>,
) -> Result<Option<TripDashboard>, String> {
    let picked = tokio::task::spawn_blocking(move || {
        app.dialog()
            .file()
            .add_filter("GPX", &["gpx"])
            .blocking_pick_file()
            .map(|value| {
                value
                    .into_path()
                    .map_err(|error| format!("Не вдалося прочитати файл маршруту: {error}"))
            })
            .transpose()
    })
    .await
    .map_err(|error| format!("Не вдалося прочитати файл маршруту: {error}"))??;
    picked
        .map(|file| state.load_route_line(&input.token, &file))
        .transpose()
}

#[tauri::command]
async fn pick_trip_folder(app: AppHandle) -> Result<Option<String>, String> {
    tokio::task::spawn_blocking(move || {
        app.dialog()
            .file()
            .blocking_pick_folder()
            .map(|value| {
                value
                    .into_path()
                    .map(|path| path.to_string_lossy().into_owned())
                    .map_err(|error| format!("Не вдалося прочитати вибрану папку: {error}"))
            })
            .transpose()
    })
    .await
    .map_err(|error| format!("Не вдалося відкрити вибір папки: {error}"))?
}

#[tauri::command]
async fn pick_operator_file(app: AppHandle) -> Result<Option<PickedFile>, String> {
    tokio::task::spawn_blocking(move || {
        app.dialog()
            .file()
            .blocking_pick_file()
            .map(|value| {
                let path = value
                    .into_path()
                    .map_err(|error| format!("Не вдалося прочитати вибраний файл: {error}"))?;
                let original_name = path
                    .file_name()
                    .and_then(|value| value.to_str())
                    .ok_or_else(|| "Назва файла має бути UTF-8".to_owned())?
                    .to_owned();
                Ok(PickedFile {
                    mime_type: mime_for_path(&path),
                    path: path.to_string_lossy().into_owned(),
                    original_name,
                })
            })
            .transpose()
    })
    .await
    .map_err(|error| format!("Не вдалося відкрити вибір файла: {error}"))?
}

#[tauri::command]
async fn save_session_document(
    input: SaveDocumentInput,
    app: AppHandle,
    state: State<'_, DesktopControlService>,
) -> Result<Option<String>, String> {
    let (document, source) = state.verified_document(&input)?;
    tokio::task::spawn_blocking(move || {
        let target = app
            .dialog()
            .file()
            .set_file_name(document.original_name.clone())
            .blocking_save_file();
        let Some(target) = target else {
            return Ok(None);
        };
        let target = target
            .into_path()
            .map_err(|error| format!("Не вдалося прочитати шлях збереження: {error}"))?;
        let copied = fs::copy(&source, &target)
            .map_err(|error| format!("Не вдалося зберегти файл: {error}"))?;
        if copied != document.size {
            let _ = fs::remove_file(&target);
            return Err("Збережений файл має неправильний розмір".to_owned());
        }
        Ok(Some(target.to_string_lossy().into_owned()))
    })
    .await
    .map_err(|error| format!("Не вдалося виконати збереження файла: {error}"))?
}

#[tauri::command]
fn trip_dashboard(
    input: SessionInput,
    state: State<'_, DesktopControlService>,
) -> Result<TripDashboard, String> {
    state.dashboard(&input.token)
}

#[tauri::command]
async fn reorder_trip_route(
    input: ReorderRouteInput,
    state: State<'_, DesktopControlService>,
) -> Result<TripDashboard, String> {
    state.reorder_route(input).await
}

#[tauri::command]
fn set_trip_figures(
    input: DispatchFiguresInput,
    state: State<'_, DesktopControlService>,
) -> Result<TripDashboard, String> {
    state.set_figures(input)
}

#[tauri::command]
async fn save_trip_point(
    input: SavePointInput,
    state: State<'_, DesktopControlService>,
) -> Result<TripDashboard, String> {
    state.save_point(input).await
}

/// Tries a remembered trip again after its folder was put in order.
#[tauri::command]
async fn retry_unopened_trip(
    input: SessionInput,
    state: State<'_, DesktopControlService>,
) -> Result<ControlUiStatus, String> {
    state.retry_unopened(input.token.trim()).await
}

/// Takes a remembered trip off the list; its folder stays where it is.
#[tauri::command]
async fn forget_unopened_trip(
    input: SessionInput,
    state: State<'_, DesktopControlService>,
) -> Result<ControlUiStatus, String> {
    state.forget_unopened(input.token.trim()).await
}

#[tauri::command]
async fn close_trip(
    input: SessionInput,
    app: AppHandle,
    state: State<'_, DesktopControlService>,
) -> Result<ClosedTrip, String> {
    let label = session_window_label(input.token.trim());
    let closed = state.close_trip(input).await?;
    // The separate window of a closed trip has nothing left to show.
    if let Some(window) = app.get_webview_window(&label) {
        let _ = window.close();
    }
    Ok(closed)
}

#[tauri::command]
async fn repeat_archived_trip(
    input: RepeatTripInput,
    state: State<'_, DesktopControlService>,
) -> Result<RepeatedTrip, String> {
    state.repeat_archived_trip(input).await
}

#[tauri::command]
fn remove_trip_point(
    input: RemovePointInput,
    state: State<'_, DesktopControlService>,
) -> Result<TripDashboard, String> {
    state.remove_point(input)
}

#[tauri::command]
async fn send_operator_document(
    input: OperatorDocumentInput,
    state: State<'_, DesktopControlService>,
) -> Result<TripDashboard, String> {
    state.add_operator_document(input).await
}

#[tauri::command]
async fn control_status(
    state: State<'_, DesktopControlService>,
) -> Result<ControlUiStatus, String> {
    state.status().await
}

#[tauri::command]
async fn register_trip(
    input: RegisterTripInput,
    state: State<'_, DesktopControlService>,
) -> Result<ControlUiStatus, String> {
    let (token, folder) = (input.token.clone(), input.folder_path.clone());
    let status = state.register_trip(input).await?;
    state.remember_session(&token, &folder)?;
    Ok(status)
}

#[tauri::command]
async fn create_manual_trip(
    input: CreateManualTripInput,
    state: State<'_, DesktopControlService>,
) -> Result<ControlUiStatus, String> {
    let (token, folder) = (input.token.clone(), input.folder_path.clone());
    let status = state.create_manual_trip(input).await?;
    state.remember_session(&token, &folder)?;
    Ok(status)
}

#[tauri::command]
async fn update_session_metadata(
    input: UpdateSessionMetadataInput,
    state: State<'_, DesktopControlService>,
) -> Result<ControlUiStatus, String> {
    state.update_session_metadata(input).await
}

#[tauri::command]
async fn open_session_window(
    input: SessionInput,
    app: AppHandle,
    state: State<'_, DesktopControlService>,
) -> Result<(), String> {
    let (display_name, token) = state.session_window_details(input.token.trim())?;
    let label = session_window_label(&token);
    let title = format!("Cargo Dispatch Control — {display_name}");

    if let Some(window) = app.get_webview_window(&label) {
        window
            .set_title(&title)
            .map_err(|error| format!("Не вдалося оновити назву вікна: {error}"))?;
        window
            .show()
            .map_err(|error| format!("Не вдалося показати вікно: {error}"))?;
        window
            .set_focus()
            .map_err(|error| format!("Не вдалося активувати вікно: {error}"))?;
        return Ok(());
    }

    WebviewWindowBuilder::new(
        &app,
        label,
        WebviewUrl::App(format!("index.html?session={token}").into()),
    )
    .title(title)
    .inner_size(1080.0, 760.0)
    .min_inner_size(760.0, 520.0)
    .resizable(true)
    .build()
    .map_err(|error| format!("Не вдалося відкрити вікно сесії: {error}"))?;
    Ok(())
}

#[tauri::command]
async fn start_loopback(
    state: State<'_, DesktopControlService>,
) -> Result<ControlUiStatus, String> {
    state.start_loopback().await
}

#[tauri::command]
async fn start_lan(
    input: StartLanInput,
    state: State<'_, DesktopControlService>,
) -> Result<ControlUiStatus, String> {
    state.start_lan(input).await
}

#[tauri::command]
fn lan_addresses() -> Vec<String> {
    local_lan_addresses()
        .iter()
        .map(ToString::to_string)
        .collect()
}

#[tauri::command]
async fn stop_browser_server(
    state: State<'_, DesktopControlService>,
) -> Result<ControlUiStatus, String> {
    state.stop().await
}

#[tauri::command]
async fn start_gateway(
    input: StartGatewayInput,
    state: State<'_, DesktopControlService>,
) -> Result<ControlUiStatus, String> {
    state.start_gateway(input).await
}

#[tauri::command]
async fn stop_gateway(state: State<'_, DesktopControlService>) -> Result<ControlUiStatus, String> {
    state.stop_gateway().await
}

pub fn run() {
    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .setup(|app| {
            let path = app.path().app_data_dir()?.join("control-state-v1.json");
            let service = DesktopControlService::with_memory(path);
            tauri::async_runtime::block_on(service.restore());
            app.manage(service);
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            control_status,
            register_trip,
            create_manual_trip,
            update_session_metadata,
            open_session_window,
            start_loopback,
            start_lan,
            lan_addresses,
            stop_browser_server,
            start_gateway,
            stop_gateway,
            pick_trip_folder,
            open_planner_package,
            pick_operator_file,
            save_session_document,
            trip_dashboard,
            reorder_trip_route,
            set_trip_figures,
            save_trip_point,
            remove_trip_point,
            close_trip,
            retry_unopened_trip,
            forget_unopened_trip,
            repeat_archived_trip,
            load_trip_line,
            browser::open_trip_route,
            send_operator_document,
        ])
        .run(tauri::generate_context!())
        .expect("failed to run Cargo Dispatch Control");
}

#[cfg(test)]
mod tests {
    use super::*;
    use cargo_dispatch_addressing_gateway::{GatewayState, router as gateway_router};
    use cargo_dispatch_contracts::{
        TripPackageHeader, TripPlanningBasis, TripPointKind, TripRoutePoint, TripVersion,
    };
    use cargo_dispatch_domain::{OperatorId, PointId, TripId, WorkingRouteId};
    use cargo_dispatch_planner::PlannerTripExportDraft;
    use cargo_dispatch_trip_files::export_package;
    use tokio::net::TcpListener;

    #[tokio::test]
    async fn connected_trips_come_back_with_the_same_link_after_a_restart() {
        let workspace = tempfile::tempdir().expect("workspace");
        let (_, folder) = create_trip(workspace.path()).expect("trip");
        let folder = folder.to_string_lossy().into_owned();
        let memory = workspace.path().join("control-state-v1.json");
        let token = "restart-session-token-0001";

        let first = DesktopControlService::with_memory(memory.clone());
        first
            .register_trip(RegisterTripInput {
                folder_path: folder.clone(),
                token: token.to_owned(),
            })
            .await
            .expect("registered");
        first.remember_session(token, &folder).expect("remembered");
        drop(first);
        // 0.6.0 and older also kept road settings in this file.
        let mut stored: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&memory).expect("memory")).expect("json");
        stored["routing"] = serde_json::json!({"base_url": "http://127.0.0.1:9"});
        std::fs::write(&memory, stored.to_string()).expect("old memory");

        let second = DesktopControlService::with_memory(memory);
        second.restore().await;
        assert!(
            second
                .sessions
                .lock()
                .expect("sessions")
                .contains_key(token)
        );
        assert!(second.server.lock().await.is_none(), "sharing stays off");
    }

    fn create_trip(root: &std::path::Path) -> std::io::Result<(TripId, PathBuf)> {
        let trip = TripId::from_bytes([21; 16]).expect("trip");
        let point = PointId::from_bytes([22; 16]).expect("point");
        let route = vec![TripRoutePoint {
            point_id: point,
            sequence: 1,
            kind: TripPointKind::Load,
            title: "Synthetic point".to_owned(),
            navigation: None,
        }];
        let draft = PlannerTripExportDraft {
            header: TripPackageHeader::new(trip, TripVersion::new(1).expect("version"), None)
                .expect("header"),
            working_route_id: WorkingRouteId::from_bytes([23; 16]).expect("route"),
            working_route_revision: 1,
            created_at_unix_ms: 1,
            created_by: OperatorId::from_bytes([24; 16]).expect("operator"),
            ordered_point_ids: vec![point],
            planning_basis: Some(TripPlanningBasis {
                vehicle_type: "synthetic truck".to_owned(),
                cargos: Vec::new(),
                route_estimate: Some(cargo_dispatch_contracts::PlannedRouteEstimate {
                    distance: Some(cargo_dispatch_contracts::PlannedDistance {
                        meters: 640_500,
                        source: cargo_dispatch_contracts::PlannedDistanceSource::Operator,
                    }),
                    drive_minutes: Some(555),
                }),
            }),
            route_geometry: None,
        };
        let package = root.join("desktop-trip.zip");
        let folder = root.join("desktop-trip");
        export_package(&package, &draft, &route)?;
        TripFolder::import(&folder, &package)?;
        Ok((trip, folder))
    }

    #[tokio::test]
    async fn the_route_for_a_map_service_has_the_open_points_in_their_order() {
        use cargo_dispatch_control_ui_contracts::MapService;

        let workspace = tempfile::tempdir().expect("workspace");
        let (_, folder) = create_trip(workspace.path()).expect("trip");
        let service = DesktopControlService::default();
        let token = "route-link-token-0001";
        service
            .register_trip(RegisterTripInput {
                folder_path: folder.to_string_lossy().into_owned(),
                token: token.to_owned(),
            })
            .await
            .expect("registered");

        let refused = service.route_link(token, MapService::GraphHopper);
        assert!(
            refused
                .expect_err("no coordinates")
                .starts_with("Маршрут не відкрито")
        );

        let trip = service.dashboard(token).expect("dashboard");
        for (index, point) in trip.points.iter().enumerate() {
            service
                .save_point(SavePointInput {
                    token: token.to_owned(),
                    based_on_version: trip.trip_version,
                    point_id: point.point_id.clone(),
                    is_new: false,
                    title: point.title.clone(),
                    // Invented coordinates.
                    coordinates: Some((50.0, 30.0 + index as f64)),
                    address: None,
                })
                .await
                .expect("coordinates");
        }
        service
            .save_point(SavePointInput {
                token: token.to_owned(),
                based_on_version: trip.trip_version,
                point_id: "7b".repeat(16),
                is_new: true,
                title: "Added".to_owned(),
                coordinates: Some((51.0, 31.0)),
                address: None,
            })
            .await
            .expect("added");
        let link = service
            .route_link(token, MapService::GraphHopper)
            .expect("address");
        assert!(link.starts_with(MapService::GraphHopper.address_start()));
        assert_eq!(link.matches("point=").count(), trip.points.len() + 1);
        assert!(link.contains("point=50.000000%2C30.000000&"));

        assert_eq!(
            service
                .dashboard(token)
                .expect("dashboard")
                .order_changed_by,
            None
        );
        let now = service.dashboard(token).expect("dashboard");
        let mut order: Vec<_> = now.points.iter().map(|p| p.point_id.clone()).collect();
        order.reverse();
        let moved = service
            .reorder_route(ReorderRouteInput {
                token: token.to_owned(),
                based_on_revision: now.local_route_revision,
                open_point_ids: order,
            })
            .await
            .expect("reordered");
        assert_eq!(moved.order_changed_by.as_deref(), Some("dispatcher"));
        let trip = moved;

        // A removed point leaves the numbers without a gap.
        let removal = |point_id: &str| RemovePointInput {
            token: token.to_owned(),
            based_on_version: trip.trip_version,
            point_id: point_id.to_owned(),
        };
        let left = service
            .remove_point(removal(&trip.points[0].point_id))
            .expect("removed");
        assert_eq!(left.points.len() + 1, trip.points.len());
        assert!(
            left.points
                .iter()
                .all(|point| point.point_id != trip.points[0].point_id)
        );
        assert!(
            (1..)
                .zip(&left.points)
                .all(|(n, point)| point.sequence == n)
        );
        assert!(
            service
                .remove_point(removal(&trip.points[0].point_id))
                .is_err()
        );
        for point in &left.points[1..] {
            service
                .remove_point(removal(&point.point_id))
                .expect("removed");
        }
        assert!(
            service
                .remove_point(removal(&left.points[0].point_id))
                .is_err(),
            "the last point stays"
        );
        assert!(
            service
                .route_link("unknown-token-000000", MapService::Google)
                .is_err()
        );
    }

    #[tokio::test]
    async fn desktop_service_rejects_invalid_manual_token_before_disk_write() -> std::io::Result<()>
    {
        let tmp = tempfile::tempdir()?;
        let folder = tmp.path().join("manual-invalid-token");
        let service = DesktopControlService::default();

        let error = service
            .create_manual_trip(CreateManualTripInput {
                folder_path: folder.to_string_lossy().into_owned(),
                token: "short".to_owned(),
                trip_id: "41414141414141414141414141414141".to_owned(),
                display_name: None,
                points: vec![
                    cargo_dispatch_control_ui_contracts::CreateManualTripPointInput {
                        point_id: "42424242424242424242424242424242".to_owned(),
                        title: "Manual point".to_owned(),
                        latitude: 49.8393,
                        longitude: 24.0296,
                        address: None,
                    },
                ],
            })
            .await
            .expect_err("invalid token must be rejected");

        assert!(error.contains("Код сесії"));
        assert!(!folder.exists());
        Ok(())
    }

    #[tokio::test]
    async fn desktop_service_rejects_duplicate_manual_trip_before_disk_write() -> std::io::Result<()>
    {
        let tmp = tempfile::tempdir()?;
        let (trip, existing_folder) = create_trip(tmp.path())?;
        let service = DesktopControlService::default();
        service
            .register_trip(RegisterTripInput {
                folder_path: existing_folder.to_string_lossy().into_owned(),
                token: "existing-trip-token-0001".to_owned(),
            })
            .await
            .expect("existing trip registers");

        let new_folder = tmp.path().join("duplicate-manual-trip");
        let error = service
            .create_manual_trip(CreateManualTripInput {
                folder_path: new_folder.to_string_lossy().into_owned(),
                token: "new-manual-token-0001".to_owned(),
                trip_id: id_hex(trip.as_bytes()),
                display_name: None,
                points: vec![
                    cargo_dispatch_control_ui_contracts::CreateManualTripPointInput {
                        point_id: "43434343434343434343434343434343".to_owned(),
                        title: "Manual point".to_owned(),
                        latitude: 49.8393,
                        longitude: 24.0296,
                        address: None,
                    },
                ],
            })
            .await
            .expect_err("duplicate trip must be rejected");

        assert!(error.contains("уже зареєстрований"));
        assert!(!new_folder.exists());
        Ok(())
    }

    #[tokio::test]
    async fn a_planner_package_becomes_a_trip_and_takes_new_versions() {
        let root = std::env::temp_dir().join(format!(
            "cargo-control-package-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("clock")
                .as_nanos()
        ));
        fs::create_dir_all(&root).expect("folder");
        let trip = TripId::from_bytes([71; 16]).expect("trip");
        let point = PointId::from_bytes([72; 16]).expect("point");
        let package = |number: u64, title: &str| {
            let route = vec![TripRoutePoint {
                point_id: point,
                sequence: 1,
                kind: TripPointKind::Load,
                title: title.to_owned(),
                navigation: None,
            }];
            let base = (number > 1).then(|| TripVersion::new(number - 1).expect("base"));
            let draft = PlannerTripExportDraft {
                header: TripPackageHeader::new(
                    trip,
                    TripVersion::new(number).expect("version"),
                    base,
                )
                .expect("header"),
                working_route_id: WorkingRouteId::from_bytes([73; 16]).expect("route"),
                working_route_revision: number,
                created_at_unix_ms: number,
                created_by: OperatorId::from_bytes([74; 16]).expect("operator"),
                ordered_point_ids: vec![point],
                planning_basis: Some(TripPlanningBasis {
                    vehicle_type: "synthetic truck".to_owned(),
                    cargos: Vec::new(),
                    route_estimate: None,
                }),
                route_geometry: None,
            };
            let path = root.join(format!("trip-v{number}.zip"));
            export_package(&path, &draft, &route).expect("package");
            path
        };
        let first = package(1, "Warehouse");
        let second = package(2, "Warehouse, gate 2");
        let third = package(3, "Warehouse, gate 3");
        let service = DesktopControlService::default();
        let token = "package-token-00000001".to_owned();
        let folder = root.join(format!("cargo-trip-{}", id_hex(trip.as_bytes())));

        let early = service
            .open_package(third.clone(), token.clone())
            .await
            .expect_err("a later version cannot start a trip");
        assert!(early.contains("версія пакета"), "{early}");
        assert!(!folder.exists());

        let opened = service
            .open_package(first.clone(), token.clone())
            .await
            .expect("first version");
        assert_eq!(opened.folder.as_deref(), folder.to_str());
        assert_eq!(opened.status.sessions.len(), 1);

        let updated = service
            .open_package(second, "package-token-00000002".to_owned())
            .await
            .expect("second version");
        assert_eq!(
            (updated.token.as_str(), updated.folder),
            (token.as_str(), None)
        );
        let dashboard = service.dashboard(&token).expect("dashboard");
        assert_eq!(dashboard.trip_version, 2);
        assert_eq!(dashboard.points[0].title, "Warehouse, gate 2");

        let figures = |version: u64, distance_m: Option<u32>| DispatchFiguresInput {
            token: token.clone(),
            based_on_version: version,
            based_on_revision: 0,
            distance_m,
            drive_minutes: None,
        };
        let outdated = service
            .set_figures(figures(1, Some(1_000)))
            .expect_err("figures for an older plan are refused");
        assert!(outdated.contains("нову версію плану"), "{outdated}");
        let corrected = service
            .set_figures(figures(2, Some(512_500)))
            .expect("figures");
        let shown = corrected.dispatch_figures.expect("shown");
        assert_eq!(
            (shown.distance_m, shown.order_changed),
            (Some(512_500), false)
        );
        assert_eq!(
            service
                .dashboard(&token)
                .expect("dashboard")
                .dispatch_figures,
            Some(shown)
        );
        let removed = service.set_figures(figures(2, None)).expect("removed");
        assert!(removed.dispatch_figures.is_none());
        service
            .set_figures(figures(2, Some(512_500)))
            .expect("figures again");

        let added = id_hex([75; 16]);
        let save =
            |version: u64, id: &str, is_new: bool, title: &str, coordinates| SavePointInput {
                token: token.clone(),
                based_on_version: version,
                point_id: id.to_owned(),
                is_new,
                title: title.to_owned(),
                coordinates,
                address: None,
            };
        let outdated = service
            .save_point(save(1, &added, true, "Yard", Some((50.5, 30.25))))
            .await
            .expect_err("a point for an older plan is refused");
        assert!(outdated.contains("нову версію плану"), "{outdated}");
        let nowhere = service
            .save_point(save(2, &added, true, "Yard", None))
            .await
            .expect_err("a new point needs coordinates");
        assert!(nowhere.contains("Некоректна точка"), "{nowhere}");
        let extended = service
            .save_point(save(2, &added, true, "Yard", Some((50.5, 30.25))))
            .await
            .expect("added point");
        assert_eq!(extended.points.len(), 2);
        assert_eq!(
            (
                extended.points[1].sequence,
                extended.points[1].title.as_str()
            ),
            (2, "Yard")
        );
        assert!(
            extended
                .dispatch_figures
                .expect("figures stay")
                .order_changed
        );
        // Without new coordinates the old ones stay.
        let renamed = service
            .save_point(save(2, &added, false, "Yard, gate 1", None))
            .await
            .expect("renamed point");
        assert_eq!(renamed.points[1].title, "Yard, gate 1");
        let navigation = renamed.points[1].navigation.as_ref().expect("coordinates");
        assert!((navigation.latitude - 50.5).abs() < 0.000_001);
        let refused = service
            .open_package(third.clone(), token.clone())
            .await
            .expect_err("a new plan does not silently replace a local edit");
        assert!(refused.contains("вже змінено"), "{refused}");

        let stale = service
            .open_package(first, token.clone())
            .await
            .expect_err("an older version is refused");
        assert!(stale.contains("версія пакета"), "{stale}");
        let broken = root.join("broken.zip");
        fs::write(&broken, b"not a package").expect("broken");
        let problem = service
            .open_package(broken, token)
            .await
            .expect_err("not a package");
        assert!(problem.contains("пакет"), "{problem}");
        let _ = fs::remove_dir_all(root);
    }

    #[tokio::test]
    async fn a_trip_made_in_control_opens_in_a_map_service_and_takes_a_route_file()
    -> std::io::Result<()> {
        use cargo_dispatch_control_ui_contracts::{CreateManualTripPointInput, MapService};

        let tmp = tempfile::tempdir()?;
        let folder = tmp.path().join("manual-line-trip");
        let service = DesktopControlService::default();
        let token = "manual-line-token-0001";
        // Invented places and line.
        let point = |id: &str, longitude: f64| CreateManualTripPointInput {
            point_id: id.repeat(16),
            title: "Synthetic".to_owned(),
            latitude: 50.0,
            longitude,
            address: None,
        };
        service
            .create_manual_trip(CreateManualTripInput {
                folder_path: folder.to_string_lossy().into_owned(),
                token: token.to_owned(),
                trip_id: "61".repeat(16),
                display_name: None,
                points: vec![point("62", 30.0), point("63", 30.1)],
            })
            .await
            .expect("manual trip created");

        let link = service
            .route_link(token, MapService::GraphHopper)
            .expect("address");
        assert_eq!(link.matches("point=").count(), 2);

        let file = tmp.path().join("route.gpx");
        std::fs::write(
            &file,
            r#"<gpx version="1.1" creator="synthetic"><trk><trkseg>
            <trkpt lat="50.0" lon="30.0"/><trkpt lat="50.05" lon="30.05"/>
            <trkpt lat="50.0" lon="30.1"/></trkseg></trk></gpx>"#,
        )?;
        let shown = service.load_route_line(token, &file).expect("line");
        assert_eq!(shown.road_geometry.expect("road line").points.len(), 3);
        let figures = shown.dispatch_figures.expect("kilometres from the file");
        assert!(figures.distance_m.is_some_and(|meters| meters > 7_000));
        assert_eq!(figures.drive_minutes, None);

        std::fs::write(&file, "not a route")?;
        assert!(
            service
                .load_route_line(token, &file)
                .expect_err("refused")
                .starts_with("Не вдалося прочитати файл маршруту")
        );

        drop(service);
        let recovered = TripFolder::open_detected(&folder)?;
        assert_eq!(
            recovered.state().route_geometry.expect("kept").points.len(),
            3
        );
        Ok(())
    }

    #[tokio::test]
    async fn desktop_service_creates_and_registers_manual_trip_without_planning_basis()
    -> std::io::Result<()> {
        let tmp = tempfile::tempdir()?;
        let folder = tmp.path().join("manual-control-trip");
        let service = DesktopControlService::default();
        let token = "manual-trip-token-0001";

        let status = service
            .create_manual_trip(CreateManualTripInput {
                folder_path: folder.to_string_lossy().into_owned(),
                token: token.to_owned(),
                trip_id: "51515151515151515151515151515151".to_owned(),
                display_name: Some("Ручний рейс 51".to_owned()),
                points: vec![
                    cargo_dispatch_control_ui_contracts::CreateManualTripPointInput {
                        point_id: "52525252525252525252525252525252".to_owned(),
                        title: "Warehouse".to_owned(),
                        latitude: 49.8393,
                        longitude: 24.0296,
                        address: Some("Lviv".to_owned()),
                    },
                    cargo_dispatch_control_ui_contracts::CreateManualTripPointInput {
                        point_id: "53535353535353535353535353535353".to_owned(),
                        title: "Customer".to_owned(),
                        latitude: 49.8430,
                        longitude: 24.0360,
                        address: None,
                    },
                ],
            })
            .await
            .expect("manual trip created");

        assert_eq!(status.sessions.len(), 1);
        assert_eq!(status.sessions[0].display_name, "Ручний рейс 51");
        let dashboard = service.dashboard(token).expect("manual dashboard");
        assert_eq!(dashboard.trip_version, 1);
        assert_eq!(dashboard.points.len(), 2);
        assert_eq!(dashboard.points[0].title, "Warehouse");
        assert_eq!(dashboard.points[1].title, "Customer");
        assert!(dashboard.planning_basis.is_none());

        drop(service);
        let recovered = TripFolder::open_detected(&folder)?;
        assert_eq!(recovered.state().route_points.len(), 2);
        assert!(recovered.planning_basis().is_none());
        assert_eq!(
            recovered.session_metadata().display_name.as_deref(),
            Some("Ручний рейс 51")
        );
        Ok(())
    }

    #[tokio::test]
    async fn desktop_service_keeps_trip_registered_when_listener_stops() -> std::io::Result<()> {
        let tmp = tempfile::tempdir()?;
        let (_trip, folder) = create_trip(tmp.path())?;
        let service = DesktopControlService::default();
        let token = "desktop-trip-token-0001";

        let registered = service
            .register_trip(RegisterTripInput {
                folder_path: folder.to_string_lossy().into_owned(),
                token: token.to_owned(),
            })
            .await
            .expect("trip registers");
        assert_eq!(registered.sessions.len(), 1);
        assert!(registered.listener.is_none());

        let running = service.start_loopback().await.expect("loopback starts");
        let listener = running.listener.expect("listener status");
        assert_eq!(listener.mode, ListenerMode::Loopback);
        assert!(listener.address.starts_with("127.0.0.1:"));
        assert!(
            running.sessions[0]
                .driver_url
                .as_deref()
                .is_some_and(|url| url.contains(token))
        );

        assert!(service.start_loopback().await.is_err());
        let stopped = service.stop().await.expect("listener stops");
        assert!(stopped.listener.is_none());
        assert_eq!(stopped.sessions.len(), 1);
        assert!(stopped.sessions[0].driver_url.is_none());

        let initial = service.dashboard(token).expect("dashboard");
        assert_eq!(initial.points.len(), 1);
        assert!(initial.documents.is_empty());

        let operator_file = tmp.path().join("operator-note.pdf");
        std::fs::write(&operator_file, b"synthetic operator document")?;
        let updated = service
            .add_operator_document(OperatorDocumentInput {
                token: token.to_owned(),
                document_id: "19191919191919191919191919191919".to_owned(),
                source_path: operator_file.to_string_lossy().into_owned(),
                original_name: "operator-note.pdf".to_owned(),
                mime_type: "application/pdf".to_owned(),
                point_id: Some(initial.points[0].point_id.clone()),
                created_at_unix_ms: 2,
            })
            .await
            .expect("operator document");
        assert_eq!(updated.documents.len(), 1);
        assert_eq!(
            updated.documents[0].direction,
            DashboardDocumentDirection::FromOperator
        );
        let save_input = SaveDocumentInput {
            token: token.to_owned(),
            document_id: updated.documents[0].document_id.clone(),
        };
        let (verified, source) = service
            .verified_document(&save_input)
            .expect("stored document verifies before native save dialog");
        assert_eq!(verified.original_name, "operator-note.pdf");
        assert_eq!(std::fs::read(source)?, b"synthetic operator document");

        Ok(())
    }

    #[tokio::test]
    async fn desktop_session_metadata_keeps_endpoint_and_current_vehicle_separate()
    -> std::io::Result<()> {
        let tmp = tempfile::tempdir()?;
        let (_trip, folder) = create_trip(tmp.path())?;
        let service = DesktopControlService::default();
        let token = "desktop-session-metadata-0001";

        let registered = service
            .register_trip(RegisterTripInput {
                folder_path: folder.to_string_lossy().into_owned(),
                token: token.to_owned(),
            })
            .await
            .expect("trip registers");
        assert!(registered.sessions[0].display_name.starts_with("trip-"));
        assert!(registered.sessions[0].endpoint_id.is_none());
        assert!(registered.sessions[0].vehicle_label.is_none());

        let updated = service
            .update_session_metadata(UpdateSessionMetadataInput {
                token: token.to_owned(),
                display_name: String::new(),
                endpoint_id: Some("31313131313131313131313131313131".to_owned()),
                endpoint_label: Some("Cab tablet".to_owned()),
                vehicle_label: Some("BC 1234 AB".to_owned()),
                vehicle_type: Some("tractor + semi-trailer".to_owned()),
            })
            .await
            .expect("metadata updates");
        let session = &updated.sessions[0];
        assert_eq!(session.display_name, "BC 1234 AB");
        assert_eq!(session.endpoint_label.as_deref(), Some("Cab tablet"));
        assert_eq!(session.vehicle_label.as_deref(), Some("BC 1234 AB"));
        assert_eq!(
            session.vehicle_type.as_deref(),
            Some("tractor + semi-trailer")
        );

        let dashboard = service.dashboard(token).expect("dashboard");
        let planned = dashboard.planning_basis.expect("planning basis");
        assert_eq!(planned.vehicle_type, "synthetic truck");
        let estimate = planned.route_estimate.expect("route estimate");
        assert_eq!(estimate.distance_m, Some(640_500));
        assert!(estimate.distance_typed);
        assert_eq!(estimate.drive_minutes, Some(555));
        assert!(planned.cargos.is_empty());
        assert_eq!(
            dashboard.actual_context.endpoint_label.as_deref(),
            Some("Cab tablet")
        );
        assert_eq!(
            dashboard.actual_context.vehicle_label.as_deref(),
            Some("BC 1234 AB")
        );
        assert_eq!(
            dashboard.actual_context.vehicle_type.as_deref(),
            Some("tractor + semi-trailer")
        );

        let renamed = service
            .update_session_metadata(UpdateSessionMetadataInput {
                token: token.to_owned(),
                display_name: "Швеція 01".to_owned(),
                endpoint_id: session.endpoint_id.clone(),
                endpoint_label: session.endpoint_label.clone(),
                vehicle_label: Some("BC 9999 AA".to_owned()),
                vehicle_type: session.vehicle_type.clone(),
            })
            .await
            .expect("operator display name updates");
        assert_eq!(renamed.sessions[0].display_name, "Швеція 01");
        assert_eq!(
            renamed.sessions[0].vehicle_label.as_deref(),
            Some("BC 9999 AA")
        );

        drop(service);
        let recovered_service = DesktopControlService::default();
        let recovered = recovered_service
            .register_trip(RegisterTripInput {
                folder_path: folder.to_string_lossy().into_owned(),
                token: "desktop-session-metadata-0002".to_owned(),
            })
            .await
            .expect("trip re-registers after restart");
        assert_eq!(recovered.sessions[0].display_name, "Швеція 01");
        assert_eq!(
            recovered.sessions[0].endpoint_label.as_deref(),
            Some("Cab tablet")
        );
        assert_eq!(
            recovered.sessions[0].vehicle_label.as_deref(),
            Some("BC 9999 AA")
        );

        Ok(())
    }

    #[tokio::test]
    async fn desktop_service_relays_real_driver_page_through_gateway() -> std::io::Result<()> {
        let tmp = tempfile::tempdir()?;
        let (_trip, folder) = create_trip(tmp.path())?;
        let service = DesktopControlService::default();
        let token = "desktop-gateway-session-0001";
        let secret = "desktop-gateway-control-secret-0001";

        service
            .register_trip(RegisterTripInput {
                folder_path: folder.to_string_lossy().into_owned(),
                token: token.to_owned(),
            })
            .await
            .expect("trip registers");

        let listener = TcpListener::bind(("127.0.0.1", 0)).await?;
        let gateway_address = listener.local_addr()?;
        let gateway = tokio::spawn(async move {
            axum::serve(
                listener,
                gateway_router(GatewayState::new(secret, 1024 * 1024)),
            )
            .await
            .expect("gateway server");
        });

        let running = service
            .start_gateway(StartGatewayInput {
                gateway_base_url: format!("http://{gateway_address}"),
                control_secret: secret.to_owned(),
            })
            .await
            .expect("gateway starts");

        let gateway_status = running.gateway.expect("gateway status");
        assert_eq!(gateway_status.total_sessions, 1);
        assert_eq!(gateway_status.active_sessions, 1);
        let public_url = running.sessions[0]
            .public_driver_url
            .clone()
            .expect("public Driver URL");
        assert!(public_url.contains(token));

        let response = reqwest::get(public_url).await.expect("public Driver page");
        assert_eq!(response.status(), reqwest::StatusCode::OK);
        let page = response.text().await.expect("Driver page body");
        assert!(page.contains("Cargo Dispatch"));
        assert!(page.contains("Документи / фото / відео"));

        // A trip is added and closed while the first driver stays connected.
        let late_token = "desktop-gateway-session-0002";
        let late_folder = tmp.path().join("late-trip");
        TripFolder::create_manual(
            &late_folder,
            ManualTripCreateDraft {
                trip_id: TripId::from_bytes([61; 16]).expect("trip"),
                route_points: vec![TripRoutePoint {
                    point_id: PointId::from_bytes([62; 16]).expect("point"),
                    sequence: 1,
                    kind: TripPointKind::Load,
                    title: "Synthetic late stop".to_owned(),
                    navigation: None,
                }],
                planning_basis: None,
            },
        )?;
        let added = service
            .register_trip(RegisterTripInput {
                folder_path: late_folder.to_string_lossy().into_owned(),
                token: late_token.to_owned(),
            })
            .await
            .expect("a trip is added while the gateway is on");
        assert_eq!(added.gateway.as_ref().expect("gateway").total_sessions, 2);
        let late_url = added
            .session(late_token)
            .and_then(|session| session.public_driver_url.clone())
            .expect("public link of the added trip");
        let mut reached = false;
        for _ in 0..100 {
            if reqwest::get(&late_url)
                .await
                .is_ok_and(|answer| answer.status().is_success())
            {
                reached = true;
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
        assert!(reached, "the driver of the added trip gets the page");

        let closed = service
            .close_trip(SessionInput {
                token: late_token.to_owned(),
            })
            .await
            .expect("a trip is closed while the gateway is on");
        assert_eq!(closed.status.gateway.expect("gateway").total_sessions, 1);
        assert!(
            !reqwest::get(&late_url)
                .await
                .expect("gateway answers")
                .status()
                .is_success()
        );
        let first_url = closed.status.sessions[0]
            .public_driver_url
            .clone()
            .expect("the first link stays");
        let first = reqwest::get(first_url).await.expect("first driver page");
        assert!(first.status().is_success());

        let stopped = service.stop_gateway().await.expect("gateway stops");
        assert!(stopped.gateway.is_none());
        assert!(stopped.sessions[0].public_driver_url.is_none());

        gateway.abort();
        Ok(())
    }

    #[tokio::test]
    async fn a_closed_trip_moves_to_the_archive_and_is_forgotten() {
        assert_eq!(utc_date(0), "1970-01-01");
        assert_eq!(utc_date(1_709_164_800), "2024-02-29");
        assert_eq!(utc_date(1_798_761_599), "2026-12-31");
        let workspace = tempfile::tempdir().expect("workspace");
        let (_, folder) = create_trip(workspace.path()).expect("trip");
        let memory = workspace.path().join("control-state-v1.json");
        let service = DesktopControlService::with_memory(memory.clone());
        let token = "closing-token-000001";
        let folder_path = folder.to_string_lossy().into_owned();
        service
            .register_trip(RegisterTripInput {
                folder_path: folder_path.clone(),
                token: token.to_owned(),
            })
            .await
            .expect("registered");
        service
            .remember_session(token, &folder_path)
            .expect("remembered");
        let input = || SessionInput {
            token: token.to_owned(),
        };

        let closed = service.close_trip(input()).await.expect("closed");
        assert!(closed.status.sessions.is_empty());
        assert!(!folder.exists());
        let archived = PathBuf::from(&closed.folder);
        assert!(archived.starts_with(workspace.path().join("Cargo Dispatch - Завершені рейси")));
        assert!(
            archived
                .join("reports")
                .join("execution_summary.json")
                .is_file()
        );
        assert!(service.dashboard(token).is_err());
        assert!(service.close_trip(input()).await.is_err());

        let next = DesktopControlService::with_memory(memory);
        next.restore().await;
        assert!(next.status().await.expect("status").sessions.is_empty());
    }

    #[tokio::test]
    async fn completed_trip_can_seed_a_fresh_repeat_without_changing_archive() {
        let workspace = tempfile::tempdir().expect("workspace");
        let (_, folder) = create_trip(workspace.path()).expect("trip");
        let service =
            DesktopControlService::with_memory(workspace.path().join("control-state.json"));
        let token = "closing-token-repeat01";
        let folder_path = folder.to_string_lossy().into_owned();
        service
            .register_trip(RegisterTripInput {
                folder_path,
                token: token.to_owned(),
            })
            .await
            .expect("registered");
        let closed = service
            .close_trip(SessionInput {
                token: token.to_owned(),
            })
            .await
            .expect("closed");
        let archive = PathBuf::from(&closed.folder);
        let before = fs::read(archive.join("checksums").join("sha256.txt")).expect("checksums");

        let repeated = service
            .repeat_archived_trip(RepeatTripInput {
                archive_folder: closed.folder,
                token: "repeat-token-000001".to_owned(),
                trip_id: "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".to_owned(),
            })
            .await
            .expect("repeat");
        assert!(archive.is_dir());
        assert_eq!(
            fs::read(archive.join("checksums").join("sha256.txt")).expect("checksums"),
            before
        );
        let restarted =
            DesktopControlService::with_memory(workspace.path().join("control-state.json"));
        restarted.restore().await;
        assert!(
            restarted.dashboard(&repeated.token).is_ok(),
            "a repeated trip comes back after a restart"
        );
        let dashboard = service.dashboard(&repeated.token).expect("dashboard");
        assert_eq!(dashboard.trip_id, "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa");
        assert!(dashboard.points.iter().all(|point| !point.completed));
        assert!(Path::new(&repeated.folder).is_dir());
        assert_ne!(Path::new(&repeated.folder), archive);
    }

    #[tokio::test]
    async fn a_trip_that_does_not_open_is_shown_with_the_reason() {
        let workspace = tempfile::tempdir().expect("workspace");
        let (_, folder) = create_trip(workspace.path()).expect("trip");
        let source = workspace.path().join("source.pdf");
        fs::write(&source, b"synthetic document").expect("source");
        TripFolder::open_detected(&folder)
            .expect("trip opens")
            .store_document(
                DocumentStoreDraft {
                    document_id: DocumentId::from_bytes([71; 16]).expect("document"),
                    direction: DocumentDirection::FromOperator,
                    original_name: "waybill.pdf".to_owned(),
                    mime_type: "application/pdf".to_owned(),
                    created_at_unix_ms: 1,
                    point_id: None,
                },
                &source,
            )
            .expect("document stored");
        let documents = folder.join("documents");
        let aside = workspace.path().join("documents-aside");
        fs::rename(&documents, &aside).expect("documents moved away");

        let memory = workspace.path().join("control-state.json");
        let token = "unopened-token-000001";
        let gone = "unopened-token-000002";
        let service = DesktopControlService::with_memory(memory.clone());
        service
            .remember_session(token, &folder.to_string_lossy())
            .expect("remembered");
        service
            .remember_session(gone, &workspace.path().join("gone").to_string_lossy())
            .expect("remembered");
        service.restore().await;

        let status = service.status().await.expect("status");
        assert!(status.sessions.is_empty());
        let reasons: Vec<_> = status.unopened.iter().map(|trip| &trip.reason).collect();
        assert_eq!(
            reasons,
            [
                &UnopenedReason::Document("waybill.pdf".to_owned()),
                &UnopenedReason::FolderMissing
            ]
        );
        assert!(service.retry_unopened(token).await.is_err());

        fs::rename(&aside, &documents).expect("documents put back");
        let status = service.retry_unopened(token).await.expect("opens now");
        assert_eq!(status.sessions.len(), 1);
        assert_eq!(status.unopened.len(), 1);
        let status = service.forget_unopened(gone).await.expect("forgotten");
        assert!(status.unopened.is_empty());

        let next = DesktopControlService::with_memory(memory);
        next.restore().await;
        let status = next.status().await.expect("status");
        assert_eq!(status.sessions.len(), 1);
        assert!(status.unopened.is_empty());
    }

    #[tokio::test]
    async fn an_interrupted_close_does_not_hide_the_trip_after_a_restart() {
        let workspace = tempfile::tempdir().expect("workspace");
        let (_, folder) = create_trip(workspace.path()).expect("trip");
        let memory = workspace.path().join("control-state.json");
        let token = "interrupted-token-0001";
        let service = DesktopControlService::with_memory(memory);
        service
            .remember_session(token, &folder.to_string_lossy())
            .expect("remembered");
        fs::create_dir_all(folder.join("reports")).expect("reports");
        fs::write(folder.join("reports").join("execution_summary.json"), "{}").expect("report");
        service.restore().await;
        assert!(service.dashboard(token).is_ok());
    }

    #[tokio::test]
    async fn a_trip_without_the_stop_of_its_cargo_can_be_repeated() {
        let workspace = tempfile::tempdir().expect("workspace");
        let stop = |byte: u8, sequence: u32| TripRoutePoint {
            point_id: PointId::from_bytes([byte; 16]).expect("point"),
            sequence,
            kind: TripPointKind::Load,
            title: format!("Synthetic stop {sequence}"),
            navigation: None,
        };
        let folder = workspace.path().join("active");
        TripFolder::create_manual(
            &folder,
            ManualTripCreateDraft {
                trip_id: TripId::from_bytes([41; 16]).expect("trip"),
                route_points: vec![stop(42, 1), stop(43, 2)],
                planning_basis: Some(TripPlanningBasis {
                    vehicle_type: "synthetic truck".to_owned(),
                    cargos: vec![cargo_dispatch_contracts::PlannedCargoBasis {
                        cargo_id: cargo_dispatch_domain::CargoId::from_bytes([44; 16])
                            .expect("cargo"),
                        title: "Synthetic cargo".to_owned(),
                        weight_kg: None,
                        pallets: None,
                        pickup_point_id: Some(PointId::from_bytes([42; 16]).expect("point")),
                        unload_point_id: Some(PointId::from_bytes([43; 16]).expect("point")),
                    }],
                    route_estimate: None,
                }),
            },
        )
        .expect("manual trip");
        let service = DesktopControlService::default();
        let token = "removed-stop-token-001".to_owned();
        service
            .register_trip(RegisterTripInput {
                folder_path: folder.to_string_lossy().into_owned(),
                token: token.clone(),
            })
            .await
            .expect("registered");
        service
            .remove_point(RemovePointInput {
                token: token.clone(),
                based_on_version: 1,
                point_id: "2b".repeat(16),
            })
            .expect("removed");
        let closed = service
            .close_trip(SessionInput { token })
            .await
            .expect("closed");
        let repeated = service
            .repeat_archived_trip(RepeatTripInput {
                archive_folder: closed.folder,
                token: "repeat-token-000002".to_owned(),
                trip_id: "bb".repeat(16),
            })
            .await
            .expect("repeat");
        let trip = service.dashboard(&repeated.token).expect("dashboard");
        let cargo = &trip.planning_basis.expect("basis").cargos[0];
        assert!(cargo.pickup_point_id.is_some() && cargo.unload_point_id.is_none());
    }

    #[tokio::test]
    async fn desktop_service_does_not_bypass_lan_validation() {
        let service = DesktopControlService::default();
        assert!(
            service
                .start_lan(StartLanInput {
                    ip: "0.0.0.0".to_owned(),
                    port: 8080,
                })
                .await
                .is_err()
        );
        assert!(
            service
                .start_lan(StartLanInput {
                    ip: "127.0.0.1".to_owned(),
                    port: 8080,
                })
                .await
                .is_err()
        );
        assert!(
            service
                .start_lan(StartLanInput {
                    ip: "8.8.8.8".to_owned(),
                    port: 8080,
                })
                .await
                .is_err()
        );
    }
}
