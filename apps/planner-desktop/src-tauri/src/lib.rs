#![forbid(unsafe_code)]

mod browser;
mod places;
mod planning;

use cargo_dispatch_contracts::{
    CURRENT_SCHEMA_VERSION, PlannedCargoBasis, TripNavigationTarget, TripPackageHeader,
    TripPlanningBasis, TripPointKind, TripRoutePoint, TripVersion, validate_trip_planning_basis,
};
use cargo_dispatch_domain::{CargoId, OperatorId, PointId, TripId, WorkingRouteId};
use cargo_dispatch_geo::GeoPoint;
use cargo_dispatch_planner::{
    PlannerTripExportDraft, WorkingRoute, WorkingRouteState, edit_manual_working_route,
    manual_working_route,
};
use cargo_dispatch_planner_ui_contracts::{
    PlannerPackageExportInput, PlannerPackageExportResult, PlannerPointInput, PlannerPointView,
    PlannerRouteView, PointActionInput, ReorderPointsInput,
};
use cargo_dispatch_trip_files::export_package as write_trip_package;
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, OpenOptions},
    io::Write,
    path::{Path, PathBuf},
    sync::Mutex,
    time::{SystemTime, UNIX_EPOCH},
};
use tauri::{AppHandle, Manager, State};
use tauri_plugin_dialog::DialogExt;

use planning::{StoredPlanning, load_planning, planning_path};

const PLANNER_JOURNAL_SCHEMA: u32 = 1;
const PLANNER_JOURNAL_FILE: &str = "planner-draft-v1.jsonl";

#[derive(Debug, Clone)]
struct ManualPoint {
    point_id: PointId,
    title: String,
    latitude: f64,
    longitude: f64,
    kind: PointKind,
}

/// What happens at a stop; journals written earlier know only manual points.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum PointKind {
    #[default]
    Manual,
    Load,
    Unload,
}

#[derive(Debug, Clone)]
struct PlannerState {
    route: WorkingRoute,
    points: BTreeMap<PointId, ManualPoint>,
    next_serial: u64,
    last_export_version: u64,
    /// The trip of the exported versions; unknown before the first export.
    exported_trip: Option<[u8; 16]>,
}

impl Default for PlannerState {
    fn default() -> Self {
        Self {
            route: manual_working_route(route_id(1), &[]).expect("empty manual route is valid"),
            points: BTreeMap::new(),
            next_serial: 2,
            last_export_version: 0,
            exported_trip: None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum PlannerDraftEvent {
    ResetRoute {
        route_serial: u64,
    },
    AddPoint {
        point_serial: u64,
        title: String,
        latitude: f64,
        longitude: f64,
        #[serde(default)]
        kind: PointKind,
    },
    RemovePoint {
        point_id: [u8; 16],
    },
    ReorderPoints {
        point_ids: Vec<[u8; 16]>,
    },
    ExportedPackage {
        trip_version: u64,
        working_route_revision: u64,
        /// Journals up to 0.9.1 have none: see `legacy_trip_id_bytes`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        trip_id: Option<[u8; 16]>,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct PlannerJournalRecord {
    schema: u32,
    event: PlannerDraftEvent,
}

struct PlannerDesktopService {
    inner: Mutex<PlannerState>,
    journal_path: Option<PathBuf>,
    operator_id: OperatorId,
    planning: Mutex<StoredPlanning>,
}

impl Default for PlannerDesktopService {
    fn default() -> Self {
        Self {
            inner: Mutex::new(PlannerState::default()),
            journal_path: None,
            operator_id: OperatorId::from_bytes(id_bytes(0x4f, 1))
                .expect("default Planner operator id is non-nil"),
            planning: Mutex::new(StoredPlanning::default()),
        }
    }
}

impl PlannerDesktopService {
    fn open(journal_path: PathBuf) -> Result<Self, String> {
        let state = recover_journal(&journal_path)?;
        let operator_id = load_or_create_operator_id(&journal_path)?;
        let planning = load_planning(&planning_path(&journal_path));
        let service = Self {
            inner: Mutex::new(state),
            journal_path: Some(journal_path),
            operator_id,
            planning: Mutex::new(planning),
        };
        Ok(service)
    }

    fn append_event(&self, event: &PlannerDraftEvent) -> Result<(), String> {
        let Some(path) = &self.journal_path else {
            return Ok(());
        };
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)
                .map_err(|error| format!("Could not create Planner data folder: {error}"))?;
        }
        let record = PlannerJournalRecord {
            schema: PLANNER_JOURNAL_SCHEMA,
            event: event.clone(),
        };
        let mut encoded = serde_json::to_vec(&record)
            .map_err(|error| format!("Could not encode Planner journal record: {error}"))?;
        encoded.push(b'\n');

        let mut file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
            .map_err(|error| format!("Could not open Planner journal: {error}"))?;
        file.write_all(&encoded)
            .map_err(|error| format!("Could not write Planner journal: {error}"))?;
        file.flush()
            .map_err(|error| format!("Could not flush Planner journal: {error}"))?;
        file.sync_data()
            .map_err(|error| format!("Could not sync Planner journal: {error}"))?;
        Ok(())
    }

    fn commit_event(
        &self,
        state: &mut PlannerState,
        event: PlannerDraftEvent,
    ) -> Result<PlannerRouteView, String> {
        let mut candidate = state.clone();
        apply_event(&mut candidate, &event)?;
        self.append_event(&event)?;
        *state = candidate;
        route_view(state)
    }

    fn status(&self) -> Result<PlannerRouteView, String> {
        let state = self
            .inner
            .lock()
            .map_err(|_| "Planner state unavailable".to_owned())?;
        route_view(&state)
    }

    fn suggested_export_file_name(&self) -> Result<String, String> {
        let state = self
            .inner
            .lock()
            .map_err(|_| "Planner state unavailable".to_owned())?;
        let suffix = hex_id(state.route.working_route_id.as_bytes())
            .chars()
            .take(12)
            .collect::<String>();
        let next_version = state
            .last_export_version
            .checked_add(1)
            .ok_or("Planner trip version overflow")?;
        Ok(format!("cargo-dispatch-trip-{suffix}-v{next_version}.zip"))
    }

    fn reset(&self) -> Result<PlannerRouteView, String> {
        let mut state = self
            .inner
            .lock()
            .map_err(|_| "Planner state unavailable".to_owned())?;
        let event = PlannerDraftEvent::ResetRoute {
            route_serial: state.next_serial,
        };
        self.commit_event(&mut state, event)
    }

    fn add_point(&self, input: PlannerPointInput) -> Result<PlannerRouteView, String> {
        validate_point(&input)?;
        let mut state = self
            .inner
            .lock()
            .map_err(|_| "Planner state unavailable".to_owned())?;
        let event = PlannerDraftEvent::AddPoint {
            point_serial: state.next_serial,
            title: input.title.trim().to_owned(),
            latitude: input.latitude,
            longitude: input.longitude,
            kind: PointKind::Manual,
        };
        self.commit_event(&mut state, event)
    }

    fn remove_point(&self, input: PointActionInput) -> Result<PlannerRouteView, String> {
        let mut state = self
            .inner
            .lock()
            .map_err(|_| "Planner state unavailable".to_owned())?;
        let id = point_from_text(&state, &input.point_id)?;
        self.commit_event(
            &mut state,
            PlannerDraftEvent::RemovePoint {
                point_id: id.as_bytes(),
            },
        )
    }

    fn reorder(&self, input: ReorderPointsInput) -> Result<PlannerRouteView, String> {
        let mut state = self
            .inner
            .lock()
            .map_err(|_| "Planner state unavailable".to_owned())?;
        if input.point_ids.len() != state.route.points.len() {
            return Err("Reorder must contain every current point exactly once".to_owned());
        }
        let order = input
            .point_ids
            .iter()
            .map(|value| point_from_text(&state, value))
            .collect::<Result<Vec<_>, String>>()?;
        self.commit_event(
            &mut state,
            PlannerDraftEvent::ReorderPoints {
                point_ids: order.into_iter().map(PointId::as_bytes).collect(),
            },
        )
    }

    fn export_trip_package(
        &self,
        input: PlannerPackageExportInput,
    ) -> Result<PlannerPackageExportResult, String> {
        let target = input.path.trim();
        if target.is_empty() {
            return Err("Package path is required".to_owned());
        }
        let path = PathBuf::from(target);
        if path
            .try_exists()
            .map_err(|error| format!("Could not inspect package path: {error}"))?
        {
            return Err("Package path already exists".to_owned());
        }
        if let Some(parent) = path
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
        {
            fs::create_dir_all(parent)
                .map_err(|error| format!("Could not create package folder: {error}"))?;
        }
        if input.cargos.is_empty() {
            return Err("At least one cargo is required for trip package export".to_owned());
        }

        // Read before the route is locked; the two are never held together.
        let vehicle = self.vehicle()?;
        let (
            working_route_id,
            revision,
            route,
            planning_basis,
            typed_left_out,
            last_export_version,
            exported_trip,
        ) = {
            let state = self
                .inner
                .lock()
                .map_err(|_| "Planner state unavailable".to_owned())?;
            let route = package_route_points(&state)?;
            let mut cargo_row_ids = BTreeSet::new();
            let cargos = input
                .cargos
                .iter()
                .map(|cargo| {
                    if cargo.row_id == 0 {
                        return Err("Cargo row id must be positive".to_owned());
                    }
                    if !cargo_row_ids.insert(cargo.row_id) {
                        return Err("Cargo row ids must be unique".to_owned());
                    }
                    let title = cargo.title.trim();
                    if title.is_empty() {
                        return Err("Cargo title is required".to_owned());
                    }
                    let pickup_point_id = cargo
                        .pickup_point_id
                        .as_deref()
                        .map(|value| point_from_text(&state, value))
                        .transpose()?;
                    let unload_point_id = cargo
                        .unload_point_id
                        .as_deref()
                        .map(|value| point_from_text(&state, value))
                        .transpose()?;
                    let cargo_id = CargoId::from_bytes(cargo_id_bytes(
                        state.route.working_route_id,
                        cargo.row_id,
                    ))
                    .map_err(|error| format!("Could not create cargo id: {error}"))?;
                    Ok(PlannedCargoBasis {
                        cargo_id,
                        title: title.to_owned(),
                        weight_kg: cargo.weight_kg,
                        pallets: cargo.pallets,
                        pickup_point_id,
                        unload_point_id,
                    })
                })
                .collect::<Result<Vec<_>, String>>()?;
            let points = route
                .iter()
                .filter_map(|point| point.navigation.as_ref())
                .map(|target| (target.latitude(), target.longitude()))
                .collect();
            let (route_estimate, typed_left_out) = planning::route_estimate(
                &input.figures,
                &hex_id(state.route.working_route_id.as_bytes()),
                state.route.current_revision,
                &planning::trip_path(&vehicle, points),
            )?;
            let planning_basis = TripPlanningBasis {
                vehicle_type: input.vehicle_type.trim().to_owned(),
                cargos,
                route_estimate,
            };
            validate_trip_planning_basis(&planning_basis, &route)
                .map_err(|error| format!("Invalid planning basis: {error:?}"))?;
            (
                state.route.working_route_id,
                state.route.current_revision,
                route,
                planning_basis,
                typed_left_out,
                state.last_export_version,
                state.exported_trip,
            )
        };

        // Later versions stay versions of the same trip.
        let trip_bytes =
            exported_trip.unwrap_or_else(|| trip_id_bytes(working_route_id, self.operator_id));
        let trip_id = TripId::from_bytes(trip_bytes)
            .map_err(|error| format!("Could not create trip id: {error}"))?;
        let next_version = last_export_version
            .checked_add(1)
            .ok_or("Planner trip version overflow")?;
        let trip_version = TripVersion::new(next_version)
            .map_err(|error| format!("Could not create trip version: {error:?}"))?;
        let base_version = if last_export_version == 0 {
            None
        } else {
            Some(
                TripVersion::new(last_export_version)
                    .map_err(|error| format!("Could not create base trip version: {error:?}"))?,
            )
        };
        let header = TripPackageHeader::new(trip_id, trip_version, base_version)
            .map_err(|error| format!("Could not create package header: {error:?}"))?;
        let created_at_unix_ms = unix_time_ms()?;
        let mut draft = PlannerTripExportDraft {
            header,
            working_route_id,
            working_route_revision: revision,
            created_at_unix_ms,
            created_by: self.operator_id,
            ordered_point_ids: route.iter().map(|point| point.point_id).collect(),
            planning_basis: Some(planning_basis),
            route_geometry: None,
        };
        if let Some(line) = self.current_line(&hex_id(working_route_id.as_bytes()), revision)? {
            draft = draft
                .with_route_geometry(line)
                .map_err(|error| format!("Could not attach route geometry: {error:?}"))?;
        }

        write_trip_package(&path, &draft, &route)
            .map_err(|error| format!("Could not export trip package: {error}"))?;

        let commit_result = (|| {
            let mut state = self
                .inner
                .lock()
                .map_err(|_| "Planner state unavailable".to_owned())?;
            if state.route.working_route_id != working_route_id
                || state.route.current_revision != revision
                || state.last_export_version != last_export_version
            {
                return Err(
                    "Planner draft or export history changed while the package was being written"
                        .to_owned(),
                );
            }
            let event = PlannerDraftEvent::ExportedPackage {
                trip_version: trip_version.get(),
                working_route_revision: revision,
                trip_id: Some(trip_bytes),
            };
            let mut candidate = state.clone();
            apply_event(&mut candidate, &event)?;
            self.append_event(&event)?;
            *state = candidate;
            Ok::<(), String>(())
        })();
        if let Err(problem) = commit_result {
            if let Err(cleanup) = fs::remove_file(&path) {
                return Err(format!(
                    "{problem}; package history was not committed and the package could not be removed: {cleanup}"
                ));
            }
            return Err(problem);
        }

        let estimate = draft
            .planning_basis
            .as_ref()
            .and_then(|basis| basis.route_estimate);
        let distance = estimate.and_then(|estimate| estimate.distance);

        Ok(PlannerPackageExportResult {
            line_included: draft.route_geometry.is_some(),
            path: path.to_string_lossy().into_owned(),
            trip_id: hex_id(trip_id.as_bytes()),
            trip_version: trip_version.get(),
            schema_major: CURRENT_SCHEMA_VERSION.major,
            schema_minor: CURRENT_SCHEMA_VERSION.minor,
            point_count: route.len(),
            cargo_count: draft
                .planning_basis
                .as_ref()
                .map_or(0, |basis| basis.cargos.len()),
            distance_m: distance.map(|distance| distance.meters),
            distance_typed: distance.is_some_and(|distance| {
                distance.source == cargo_dispatch_contracts::PlannedDistanceSource::Operator
            }),
            drive_minutes: estimate.and_then(|estimate| estimate.drive_minutes),
            typed_left_out,
        })
    }
}

fn recover_journal(path: &Path) -> Result<PlannerState, String> {
    if !path
        .try_exists()
        .map_err(|error| format!("Could not inspect Planner journal: {error}"))?
    {
        return Ok(PlannerState::default());
    }

    let bytes =
        fs::read(path).map_err(|error| format!("Could not read Planner journal: {error}"))?;
    let mut state = PlannerState::default();
    let mut line_start = 0;

    for (index, byte) in bytes.iter().enumerate() {
        if *byte != b'\n' {
            continue;
        }
        let line = &bytes[line_start..index];
        line_start = index + 1;
        if line.iter().all(u8::is_ascii_whitespace) {
            continue;
        }
        let record: PlannerJournalRecord = serde_json::from_slice(line)
            .map_err(|error| format!("Planner journal contains an invalid record: {error}"))?;
        if record.schema != PLANNER_JOURNAL_SCHEMA {
            return Err(format!(
                "Unsupported Planner journal schema: {}",
                record.schema
            ));
        }
        apply_event(&mut state, &record.event)?;
    }

    // A crash can leave only the final append without its newline. Because a command
    // is acknowledged only after write + flush + sync_data, that incomplete tail was
    // never committed and is intentionally ignored during recovery. It is also cut
    // off: the next record would otherwise continue the broken line.
    if line_start < bytes.len() {
        OpenOptions::new()
            .write(true)
            .open(path)
            .and_then(|file| {
                file.set_len(line_start as u64)?;
                file.sync_data()
            })
            .map_err(|error| format!("Could not write Planner journal: {error}"))?;
    }
    Ok(state)
}

fn apply_event(state: &mut PlannerState, event: &PlannerDraftEvent) -> Result<(), String> {
    match event {
        PlannerDraftEvent::ResetRoute { route_serial } => {
            consume_serial(state, *route_serial)?;
            state.route = manual_working_route(route_id(*route_serial), &[])
                .map_err(|error| format!("Could not recover manual route: {error:?}"))?;
            state.points.clear();
            state.last_export_version = 0;
            state.exported_trip = None;
        }
        PlannerDraftEvent::AddPoint {
            point_serial,
            title,
            latitude,
            longitude,
            kind,
        } => {
            let input = PlannerPointInput {
                title: title.clone(),
                latitude: *latitude,
                longitude: *longitude,
            };
            validate_point(&input)?;
            consume_serial(state, *point_serial)?;
            let id = point_id(*point_serial);
            let mut order = state
                .route
                .points
                .iter()
                .map(|point| point.point_id)
                .collect::<Vec<_>>();
            order.push(id);
            let updated = edit_manual_working_route(&state.route, &order)
                .map_err(|error| format!("Planner rejected recovered point edit: {error:?}"))?;
            state.points.insert(
                id,
                ManualPoint {
                    point_id: id,
                    title: title.clone(),
                    latitude: *latitude,
                    longitude: *longitude,
                    kind: *kind,
                },
            );
            state.route = updated;
        }
        PlannerDraftEvent::RemovePoint { point_id: bytes } => {
            let id = PointId::from_bytes(*bytes)
                .map_err(|error| format!("Planner journal contains invalid point id: {error:?}"))?;
            if !state.points.contains_key(&id) {
                return Err("Planner journal removes an unknown point".to_owned());
            }
            let order = state
                .route
                .points
                .iter()
                .map(|point| point.point_id)
                .filter(|candidate| *candidate != id)
                .collect::<Vec<_>>();
            let updated = edit_manual_working_route(&state.route, &order)
                .map_err(|error| format!("Planner rejected recovered point removal: {error:?}"))?;
            state.route = updated;
            state.points.remove(&id);
        }
        PlannerDraftEvent::ReorderPoints { point_ids } => {
            let order = point_ids
                .iter()
                .copied()
                .map(|bytes| {
                    PointId::from_bytes(bytes).map_err(|error| {
                        format!("Planner journal contains invalid point id: {error:?}")
                    })
                })
                .collect::<Result<Vec<_>, String>>()?;
            let known = state.points.keys().copied().collect::<BTreeSet<_>>();
            let proposed = order.iter().copied().collect::<BTreeSet<_>>();
            if order.len() != state.route.points.len()
                || proposed.len() != order.len()
                || proposed != known
            {
                return Err("Planner journal contains an invalid point order".to_owned());
            }
            state.route = edit_manual_working_route(&state.route, &order)
                .map_err(|error| format!("Planner rejected recovered point order: {error:?}"))?;
        }
        PlannerDraftEvent::ExportedPackage {
            trip_version,
            working_route_revision,
            trip_id,
        } => {
            if *working_route_revision != state.route.current_revision {
                return Err(
                    "Planner journal export revision does not match current draft".to_owned(),
                );
            }
            let expected = state
                .last_export_version
                .checked_add(1)
                .ok_or("Planner trip version overflow")?;
            if *trip_version != expected || *trip_version == 0 {
                return Err(format!(
                    "Planner journal trip version mismatch: expected {expected}, got {trip_version}"
                ));
            }
            state.last_export_version = *trip_version;
            state.exported_trip =
                Some(trip_id.unwrap_or_else(|| legacy_trip_id_bytes(state.route.working_route_id)));
        }
    }
    Ok(())
}

fn consume_serial(state: &mut PlannerState, serial: u64) -> Result<(), String> {
    if serial != state.next_serial {
        return Err(format!(
            "Planner journal serial mismatch: expected {}, got {serial}",
            state.next_serial
        ));
    }
    state.next_serial = serial.checked_add(1).ok_or("Planner id overflow")?;
    Ok(())
}

fn id_bytes(kind: u8, serial: u64) -> [u8; 16] {
    let mut bytes = [0_u8; 16];
    bytes[0] = kind;
    bytes[8..].copy_from_slice(&serial.to_be_bytes());
    bytes
}

fn load_or_create_operator_id(journal_path: &Path) -> Result<OperatorId, String> {
    let path = journal_path.with_extension("operator-id.bin");
    if path
        .try_exists()
        .map_err(|error| format!("Could not inspect Planner operator id: {error}"))?
    {
        let bytes = fs::read(&path)
            .map_err(|error| format!("Could not read Planner operator id: {error}"))?;
        let bytes: [u8; 16] = bytes
            .try_into()
            .map_err(|_| "Planner operator id file is invalid".to_owned())?;
        return OperatorId::from_bytes(bytes)
            .map_err(|error| format!("Planner operator id is invalid: {error}"));
    }

    let serial = unix_time_ms()? ^ (u64::from(std::process::id()) << 32) ^ 0x504c_414e_4e45_5201;
    let operator = OperatorId::from_bytes(id_bytes(0x4f, serial.max(1)))
        .map_err(|error| format!("Could not create Planner operator id: {error}"))?;
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .map_err(|error| format!("Could not create Planner data folder: {error}"))?;
    }
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&path)
        .map_err(|error| format!("Could not create Planner operator id: {error}"))?;
    file.write_all(&operator.as_bytes())
        .map_err(|error| format!("Could not write Planner operator id: {error}"))?;
    file.flush()
        .map_err(|error| format!("Could not flush Planner operator id: {error}"))?;
    file.sync_data()
        .map_err(|error| format!("Could not sync Planner operator id: {error}"))?;
    Ok(operator)
}

fn unix_time_ms() -> Result<u64, String> {
    let millis = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|error| format!("System clock is before Unix epoch: {error}"))?
        .as_millis();
    u64::try_from(millis).map_err(|_| "System time does not fit package timestamp".to_owned())
}

/// The route number starts anew on every computer, so the trip also carries a
/// part of the operator id: trips of two Planners are never taken for one.
fn trip_id_bytes(route_id: WorkingRouteId, operator_id: OperatorId) -> [u8; 16] {
    let mut bytes = legacy_trip_id_bytes(route_id);
    bytes[1..8].copy_from_slice(&operator_id.as_bytes()[9..]);
    bytes
}

/// The trip id of packages exported by versions up to 0.9.1.
fn legacy_trip_id_bytes(route_id: WorkingRouteId) -> [u8; 16] {
    let mut bytes = route_id.as_bytes();
    bytes[0] = 0x54;
    bytes
}

fn cargo_id_bytes(route_id: WorkingRouteId, row_id: u64) -> [u8; 16] {
    let mut bytes = route_id.as_bytes();
    bytes[0] = 0x43;
    let discriminator = row_id;
    let mut tail = [0_u8; 8];
    tail.copy_from_slice(&bytes[8..]);
    let mixed = u64::from_be_bytes(tail).rotate_left(17) ^ discriminator;
    bytes[8..].copy_from_slice(&mixed.to_be_bytes());
    bytes
}

fn coordinate_e7(value: f64, limit: f64, label: &str) -> Result<i32, String> {
    if !value.is_finite() || !(-limit..=limit).contains(&value) {
        return Err(format!("Invalid {label} e7 coordinate"));
    }
    let scaled = (value * 10_000_000.0).round();
    if scaled < f64::from(i32::MIN) || scaled > f64::from(i32::MAX) {
        return Err(format!("{label} does not fit e7 coordinate"));
    }
    Ok(scaled as i32)
}

fn package_route_points(state: &PlannerState) -> Result<Vec<TripRoutePoint>, String> {
    state
        .route
        .points
        .iter()
        .enumerate()
        .map(|(index, route_point)| {
            let point = state
                .points
                .get(&route_point.point_id)
                .ok_or_else(|| "Planner point metadata is missing".to_owned())?;
            Ok(TripRoutePoint {
                point_id: point.point_id,
                sequence: u32::try_from(index + 1)
                    .map_err(|_| "Planner route contains too many points".to_owned())?,
                kind: match point.kind {
                    PointKind::Manual => TripPointKind::Custom("manual".to_owned()),
                    PointKind::Load => TripPointKind::Load,
                    PointKind::Unload => TripPointKind::Unload,
                },
                title: point.title.clone(),
                navigation: Some(TripNavigationTarget {
                    latitude_e7: coordinate_e7(point.latitude, 90.0, "latitude")?,
                    longitude_e7: coordinate_e7(point.longitude, 180.0, "longitude")?,
                    address: None,
                }),
            })
        })
        .collect()
}

fn route_id(serial: u64) -> WorkingRouteId {
    WorkingRouteId::from_bytes(id_bytes(0x52, serial)).expect("route id is non-nil")
}

fn point_id(serial: u64) -> PointId {
    PointId::from_bytes(id_bytes(0x50, serial)).expect("point id is non-nil")
}

fn hex_id(bytes: [u8; 16]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn validate_point(input: &PlannerPointInput) -> Result<(), String> {
    if input.title.trim().is_empty() {
        return Err("Point title is required".to_owned());
    }
    if !input.latitude.is_finite() || !(-90.0..=90.0).contains(&input.latitude) {
        return Err("Latitude must be between -90 and 90".to_owned());
    }
    if !input.longitude.is_finite() || !(-180.0..=180.0).contains(&input.longitude) {
        return Err("Longitude must be between -180 and 180".to_owned());
    }
    Ok(())
}

fn point_from_text(state: &PlannerState, value: &str) -> Result<PointId, String> {
    state
        .points
        .keys()
        .copied()
        .find(|id| hex_id(id.as_bytes()) == value)
        .ok_or_else(|| "Unknown point id".to_owned())
}

fn route_view(state: &PlannerState) -> Result<PlannerRouteView, String> {
    let points = state
        .route
        .points
        .iter()
        .enumerate()
        .map(|(index, route_point)| {
            let point = state
                .points
                .get(&route_point.point_id)
                .ok_or_else(|| "Planner point metadata is missing".to_owned())?;
            Ok(PlannerPointView {
                point_id: hex_id(point.point_id.as_bytes()),
                sequence: index + 1,
                title: point.title.clone(),
                latitude: point.latitude,
                longitude: point.longitude,
            })
        })
        .collect::<Result<Vec<_>, String>>()?;
    let state_name = match state.route.state {
        WorkingRouteState::Draft => "draft",
        WorkingRouteState::Selected => "selected",
        WorkingRouteState::Negotiating => "negotiating",
        WorkingRouteState::PartiallyConfirmed => "partially_confirmed",
        WorkingRouteState::Ready => "ready",
        WorkingRouteState::TransferredToControl => "transferred_to_control",
        WorkingRouteState::Replanning => "replanning",
        WorkingRouteState::Cancelled => "cancelled",
    };
    Ok(PlannerRouteView {
        working_route_id: hex_id(state.route.working_route_id.as_bytes()),
        revision: state.route.current_revision,
        state: state_name.to_owned(),
        points,
    })
}

#[tauri::command]
fn planner_status(state: State<'_, PlannerDesktopService>) -> Result<PlannerRouteView, String> {
    state.status()
}

#[tauri::command]
fn planner_reset_route(
    state: State<'_, PlannerDesktopService>,
) -> Result<PlannerRouteView, String> {
    state.reset()
}

#[tauri::command]
fn planner_add_point(
    input: PlannerPointInput,
    state: State<'_, PlannerDesktopService>,
) -> Result<PlannerRouteView, String> {
    state.add_point(input)
}

#[tauri::command]
fn planner_remove_point(
    input: PointActionInput,
    state: State<'_, PlannerDesktopService>,
) -> Result<PlannerRouteView, String> {
    state.remove_point(input)
}

#[tauri::command]
fn planner_reorder_points(
    input: ReorderPointsInput,
    state: State<'_, PlannerDesktopService>,
) -> Result<PlannerRouteView, String> {
    state.reorder(input)
}

#[tauri::command]
fn planner_export_package(
    input: PlannerPackageExportInput,
    state: State<'_, PlannerDesktopService>,
) -> Result<PlannerPackageExportResult, String> {
    state.export_trip_package(input)
}

#[tauri::command]
async fn planner_pick_export_path(
    app: AppHandle,
    state: State<'_, PlannerDesktopService>,
) -> Result<Option<String>, String> {
    let file_name = state.suggested_export_file_name()?;
    tokio::task::spawn_blocking(move || {
        app.dialog()
            .file()
            .set_file_name(file_name)
            .blocking_save_file()
            .map(|value| {
                value
                    .into_path()
                    .map(|path| path.to_string_lossy().into_owned())
                    .map_err(|error| format!("Could not read selected package path: {error}"))
            })
            .transpose()
    })
    .await
    .map_err(|error| format!("Could not open package save dialog: {error}"))?
}

pub fn run() {
    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .setup(|app| {
            let app_data_dir = app.path().app_data_dir()?;
            fs::create_dir_all(&app_data_dir)?;
            let service = PlannerDesktopService::open(app_data_dir.join(PLANNER_JOURNAL_FILE))
                .map_err(std::io::Error::other)?;
            app.manage(service);
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            planner_status,
            planner_reset_route,
            planner_add_point,
            planner_remove_point,
            planner_reorder_points,
            planner_export_package,
            planner_pick_export_path,
            planning::planner_planning_status,
            planning::planner_planning_package,
            planning::planner_planning_update,
            planning::planner_planning_open,
            planning::planner_planning_save,
            planning::planner_open_line,
            planning::planner_remove_line,
            planning::planner_planning_propose,
            planning::planner_planning_apply,
            planning::planner_vehicle_type_save,
            planning::planner_vehicle_type_use,
            planning::planner_vehicle_type_remove,
            browser::planner_open_route,
            places::planner_place_resolve
        ])
        .run(tauri::generate_context!())
        .expect("Cargo Dispatch Planner failed");
}

#[cfg(test)]
mod window_test;

#[cfg(test)]
mod tests {
    use super::*;
    use cargo_dispatch_planner_ui_contracts::{
        FigureDraft, FiguresDraft, PlannerPackageCargoInput,
    };
    use std::time::{SystemTime, UNIX_EPOCH};

    fn point(title: &str, latitude: f64, longitude: f64) -> PlannerPointInput {
        PlannerPointInput {
            title: title.to_owned(),
            latitude,
            longitude,
        }
    }

    fn unique_journal(name: &str) -> PathBuf {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock")
            .as_nanos();
        std::env::temp_dir().join(format!(
            "cargo-dispatch-planner-{name}-{}-{nonce}.jsonl",
            std::process::id()
        ))
    }

    #[test]
    fn manual_route_service_uses_core_revision_for_add_reorder_remove() {
        let service = PlannerDesktopService::default();
        let initial = service.status().expect("initial");
        assert_eq!(initial.revision, 1);
        assert_eq!(initial.state, "draft");
        assert!(initial.points.is_empty());
        assert_eq!(
            service
                .add_point(point("A", 49.8393, 24.0296))
                .expect("A")
                .revision,
            2
        );
        assert_eq!(
            service
                .add_point(point("B", 49.8430, 24.0360))
                .expect("B")
                .revision,
            3
        );
        let current = service.add_point(point("C", 49.8500, 24.0500)).expect("C");
        assert_eq!(current.revision, 4);
        let reordered = service
            .reorder(ReorderPointsInput {
                point_ids: vec![
                    current.points[2].point_id.clone(),
                    current.points[0].point_id.clone(),
                    current.points[1].point_id.clone(),
                ],
            })
            .expect("reorder");
        assert_eq!(reordered.revision, 5);
        assert_eq!(
            reordered
                .points
                .iter()
                .map(|point| point.title.as_str())
                .collect::<Vec<_>>(),
            vec!["C", "A", "B"]
        );
        assert_eq!(reordered.state, "draft");
        let removed = service
            .remove_point(PointActionInput {
                point_id: reordered.points[1].point_id.clone(),
            })
            .expect("remove");
        assert_eq!(removed.revision, 6);
        assert_eq!(
            removed
                .points
                .iter()
                .map(|point| point.title.as_str())
                .collect::<Vec<_>>(),
            vec!["C", "B"]
        );
    }

    #[test]
    fn invalid_coordinates_do_not_change_revision() {
        let service = PlannerDesktopService::default();
        assert!(service.add_point(point("bad", 91.0, 24.0)).is_err());
        assert_eq!(service.status().expect("status").revision, 1);
    }

    #[test]
    fn journal_recovers_route_order_revision_and_next_id() {
        let path = unique_journal("recovery");
        let service = PlannerDesktopService::open(path.clone()).expect("open journal");
        let first = service
            .add_point(point("Warehouse", 49.8393, 24.0296))
            .expect("first");
        let second = service
            .add_point(point("Customer", 49.8430, 24.0360))
            .expect("second");
        let reordered = service
            .reorder(ReorderPointsInput {
                point_ids: vec![
                    second.points[1].point_id.clone(),
                    first.points[0].point_id.clone(),
                ],
            })
            .expect("reorder");
        assert_eq!(reordered.revision, 4);
        drop(service);

        let recovered = PlannerDesktopService::open(path.clone()).expect("recover");
        let view = recovered.status().expect("status");
        assert_eq!(view.revision, 4);
        assert_eq!(
            view.points
                .iter()
                .map(|point| point.title.as_str())
                .collect::<Vec<_>>(),
            vec!["Customer", "Warehouse"]
        );
        let after_restart = recovered
            .add_point(point("After restart", 49.8500, 24.0500))
            .expect("new point");
        assert_eq!(after_restart.revision, 5);
        assert_ne!(
            after_restart.points[2].point_id,
            after_restart.points[0].point_id
        );
        assert_ne!(
            after_restart.points[2].point_id,
            after_restart.points[1].point_id
        );

        let _ = fs::remove_file(path);
    }

    #[test]
    fn package_export_file_name_tracks_next_trip_version() {
        let journal = unique_journal("package-export-file-name");
        let service = PlannerDesktopService::open(journal.clone()).expect("open Planner");
        service
            .add_point(point("Warehouse", 49.8393, 24.0296))
            .expect("warehouse");

        let first_name = service
            .suggested_export_file_name()
            .expect("first file name");
        assert!(first_name.ends_with("-v1.zip"));

        let package = journal.with_extension("trip-v1.zip");
        service
            .export_trip_package(PlannerPackageExportInput {
                path: package.to_string_lossy().into_owned(),
                vehicle_type: "truck".to_owned(),
                cargos: vec![PlannerPackageCargoInput {
                    row_id: 1,
                    title: "Synthetic cargo".to_owned(),
                    weight_kg: None,
                    pallets: None,
                    pickup_point_id: None,
                    unload_point_id: None,
                }],
                figures: FiguresDraft::default(),
            })
            .expect("first export");

        let second_name = service
            .suggested_export_file_name()
            .expect("second file name");
        assert!(second_name.ends_with("-v2.zip"));

        let _ = fs::remove_file(&package);
        let _ = fs::remove_file(journal.with_extension("operator-id.bin"));
        let _ = fs::remove_file(journal);
    }

    #[test]
    fn the_package_carries_typed_figures_or_the_straight_distance() {
        let journal = unique_journal("package-route-estimate");
        let service = PlannerDesktopService::open(journal.clone()).expect("open Planner");
        service
            .add_point(point("Warehouse", 49.8393, 24.0296))
            .expect("warehouse");
        let route = service
            .add_point(point("Customer", 49.8430, 24.0360))
            .expect("customer");
        let typed = |value: &str, revision: u64| FigureDraft {
            value: value.to_owned(),
            route_id: route.working_route_id.clone(),
            revision,
        };
        let export = |name: &str, distance_km: FigureDraft, drive_time: FigureDraft| {
            service.export_trip_package(PlannerPackageExportInput {
                path: journal.with_extension(name).to_string_lossy().into_owned(),
                vehicle_type: "truck".to_owned(),
                cargos: vec![PlannerPackageCargoInput {
                    row_id: 1,
                    title: "Synthetic cargo".to_owned(),
                    weight_kg: None,
                    pallets: None,
                    pickup_point_id: None,
                    unload_point_id: None,
                }],
                figures: FiguresDraft {
                    distance_km,
                    drive_time,
                },
            })
        };
        let nothing = FigureDraft::default;

        let plain = export("estimate-1.zip", nothing(), nothing()).expect("without figures");
        let straight = plain.distance_m.expect("straight distance");
        assert!((500..800).contains(&straight), "{straight}");
        assert!(!plain.distance_typed && !plain.typed_left_out);
        assert_eq!(plain.drive_minutes, None);

        let now = route.revision;
        let entered = export("estimate-2.zip", typed("640,5", now), typed("9:15", now))
            .expect("typed figures");
        assert_eq!(entered.distance_m, Some(640_500));
        assert!(entered.distance_typed && !entered.typed_left_out);
        assert_eq!(entered.drive_minutes, Some(555));
        let folder = journal.with_extension("estimate-import");
        // The second version follows the first into the same trip.
        let first = Path::new(&plain.path);
        cargo_dispatch_trip_files::TripFolder::import(&folder, first).expect("first version");
        let second = Path::new(&entered.path);
        let imported =
            cargo_dispatch_trip_files::TripFolder::import(&folder, second).expect("import");
        let carried = imported
            .planning_basis()
            .and_then(|basis| basis.route_estimate)
            .expect("estimate in the package");
        assert_eq!(carried.drive_minutes, Some(555));
        drop(imported);

        let old = now - 1;
        let stale = export("estimate-3.zip", typed("640,5", old), typed("9:15", old))
            .expect("outdated figures are left out");
        assert_eq!(stale.distance_m, Some(straight));
        assert!(!stale.distance_typed && stale.typed_left_out);
        assert_eq!(stale.drive_minutes, None);

        let problem =
            export("estimate-4.zip", nothing(), typed("9:75", now)).expect_err("unreadable time");
        assert!(problem.starts_with("The typed driving time"));
        assert!(!journal.with_extension("estimate-4.zip").exists());

        for name in ["estimate-1.zip", "estimate-2.zip", "estimate-3.zip"] {
            let _ = fs::remove_file(journal.with_extension(name));
        }
        let _ = fs::remove_dir_all(folder);
        let _ = fs::remove_file(journal.with_extension("operator-id.bin"));
        let _ = fs::remove_file(journal);
    }

    #[test]
    fn cargo_id_survives_removing_an_earlier_cargo_row_between_versions() {
        let journal = unique_journal("package-export-stable-cargo-id");
        let package_v1 = journal.with_extension("stable-cargo-v1.zip");
        let package_v2 = journal.with_extension("stable-cargo-v2.zip");
        let imported_path = journal.with_extension("stable-cargo-import");

        let service = PlannerDesktopService::open(journal.clone()).expect("open Planner");
        service
            .add_point(point("Warehouse", 49.8393, 24.0296))
            .expect("warehouse");
        let route = service
            .add_point(point("Customer", 49.8430, 24.0360))
            .expect("customer");

        let first_cargo = PlannerPackageCargoInput {
            row_id: 10,
            title: "First cargo".to_owned(),
            weight_kg: Some(1_000),
            pallets: None,
            pickup_point_id: Some(route.points[0].point_id.clone()),
            unload_point_id: Some(route.points[1].point_id.clone()),
        };
        let stable_cargo = PlannerPackageCargoInput {
            row_id: 20,
            title: "Stable cargo".to_owned(),
            weight_kg: Some(2_000),
            pallets: Some(2),
            pickup_point_id: Some(route.points[0].point_id.clone()),
            unload_point_id: Some(route.points[1].point_id.clone()),
        };

        service
            .export_trip_package(PlannerPackageExportInput {
                path: package_v1.to_string_lossy().into_owned(),
                vehicle_type: "truck".to_owned(),
                cargos: vec![first_cargo, stable_cargo.clone()],
                figures: FiguresDraft::default(),
            })
            .expect("export v1");

        service
            .export_trip_package(PlannerPackageExportInput {
                path: package_v2.to_string_lossy().into_owned(),
                vehicle_type: "truck".to_owned(),
                cargos: vec![stable_cargo],
                figures: FiguresDraft::default(),
            })
            .expect("export v2");

        let imported = cargo_dispatch_trip_files::TripFolder::import(&imported_path, &package_v1)
            .expect("import v1");
        let stable_id = imported
            .planning_basis()
            .expect("v1 planning basis")
            .cargos
            .iter()
            .find(|cargo| cargo.title == "Stable cargo")
            .expect("stable cargo in v1")
            .cargo_id;
        drop(imported);

        let imported = cargo_dispatch_trip_files::TripFolder::import(&imported_path, &package_v2)
            .expect("import v2");
        let basis = imported.planning_basis().expect("v2 planning basis");
        assert_eq!(basis.cargos.len(), 1);
        assert_eq!(basis.cargos[0].title, "Stable cargo");
        assert_eq!(basis.cargos[0].cargo_id, stable_id);

        let _ = fs::remove_file(&package_v1);
        let _ = fs::remove_file(&package_v2);
        let _ = fs::remove_dir_all(&imported_path);
        let _ = fs::remove_file(journal.with_extension("operator-id.bin"));
        let _ = fs::remove_file(journal);
    }

    #[test]
    fn package_export_requires_at_least_one_cargo() {
        let journal = unique_journal("package-export-no-cargo");
        let service = PlannerDesktopService::open(journal.clone()).expect("open Planner");
        service
            .add_point(point("Warehouse", 49.8393, 24.0296))
            .expect("warehouse");

        let package = journal.with_extension("trip-package.zip");
        let error = service
            .export_trip_package(PlannerPackageExportInput {
                path: package.to_string_lossy().into_owned(),
                vehicle_type: "truck".to_owned(),
                cargos: Vec::new(),
                figures: FiguresDraft::default(),
            })
            .expect_err("cargo description is required");

        assert!(error.contains("At least one cargo"));
        assert!(!package.exists());

        let _ = fs::remove_file(journal.with_extension("operator-id.bin"));
        let _ = fs::remove_file(journal);
    }

    #[test]
    fn package_export_version_survives_restart_and_imports_as_next_version() {
        let journal = unique_journal("package-export-version-history");
        let package_v1 = journal.with_extension("trip-v1.zip");
        let package_v2 = journal.with_extension("trip-v2.zip");
        let imported_path = journal.with_extension("imported-versioned-trip");

        let service = PlannerDesktopService::open(journal.clone()).expect("open Planner");
        service
            .add_point(point("Warehouse", 49.8393, 24.0296))
            .expect("warehouse");
        let route = service
            .add_point(point("Customer", 49.8430, 24.0360))
            .expect("customer");
        let cargo = PlannerPackageCargoInput {
            row_id: 1,
            title: "Synthetic cargo".to_owned(),
            weight_kg: Some(8_000),
            pallets: Some(10),
            pickup_point_id: Some(route.points[0].point_id.clone()),
            unload_point_id: Some(route.points[1].point_id.clone()),
        };

        let first = service
            .export_trip_package(PlannerPackageExportInput {
                path: package_v1.to_string_lossy().into_owned(),
                vehicle_type: "truck".to_owned(),
                cargos: vec![cargo.clone()],
                figures: FiguresDraft::default(),
            })
            .expect("first export");
        assert_eq!(first.trip_version, 1);
        drop(service);

        let reopened = PlannerDesktopService::open(journal.clone()).expect("reopen Planner");
        let second = reopened
            .export_trip_package(PlannerPackageExportInput {
                path: package_v2.to_string_lossy().into_owned(),
                vehicle_type: "truck".to_owned(),
                cargos: vec![cargo],
                figures: FiguresDraft::default(),
            })
            .expect("second export");
        assert_eq!(second.trip_id, first.trip_id);
        assert_eq!(second.trip_version, 2);

        let imported = cargo_dispatch_trip_files::TripFolder::import(&imported_path, &package_v1)
            .expect("import v1");
        assert_eq!(imported.state().current_version.get(), 1);
        drop(imported);
        let imported = cargo_dispatch_trip_files::TripFolder::import(&imported_path, &package_v2)
            .expect("import v2");
        assert_eq!(imported.state().current_version.get(), 2);

        let _ = fs::remove_file(&package_v1);
        let _ = fs::remove_file(&package_v2);
        let _ = fs::remove_dir_all(&imported_path);
        let _ = fs::remove_file(journal.with_extension("operator-id.bin"));
        let _ = fs::remove_file(journal);
    }

    #[test]
    fn package_export_roundtrips_the_planning_basis() {
        let journal = unique_journal("package-export");
        let service = PlannerDesktopService::open(journal.clone()).expect("open Planner");
        let first = service
            .add_point(point("Warehouse", 49.8393, 24.0296))
            .expect("warehouse");
        let route = service
            .add_point(point("Customer", 49.8430, 24.0360))
            .expect("customer");

        let package = journal.with_extension("trip-package.zip");
        let imported_path = journal.with_extension("imported-trip");
        let result = service
            .export_trip_package(PlannerPackageExportInput {
                path: package.to_string_lossy().into_owned(),
                vehicle_type: "synthetic vehicle".to_owned(),
                cargos: vec![PlannerPackageCargoInput {
                    row_id: 1,
                    title: "Synthetic cargo".to_owned(),
                    weight_kg: Some(12_500),
                    pallets: Some(18),
                    pickup_point_id: Some(first.points[0].point_id.clone()),
                    unload_point_id: Some(route.points[1].point_id.clone()),
                }],
                figures: FiguresDraft::default(),
            })
            .expect("export package");

        assert_eq!(result.schema_major, 1);
        assert_eq!(result.schema_minor, 5);
        assert_eq!(result.trip_version, 1);
        assert_eq!(result.point_count, 2);
        assert_eq!(result.cargo_count, 1);
        assert_eq!(service.status().expect("draft"), route);

        let imported = cargo_dispatch_trip_files::TripFolder::import(&imported_path, &package)
            .expect("import exported package");
        assert_eq!(hex_id(imported.trip_id().as_bytes()), result.trip_id);
        let basis = imported.planning_basis().expect("planning basis");
        assert_eq!(basis.vehicle_type, "synthetic vehicle");
        assert_eq!(basis.cargos.len(), 1);
        assert_eq!(basis.cargos[0].title, "Synthetic cargo");
        assert_eq!(basis.cargos[0].weight_kg, Some(12_500));
        assert_eq!(basis.cargos[0].pallets, Some(18));
        let (expected_pickup, expected_unload) = {
            let state = service.inner.lock().expect("Planner state");
            (
                state.route.points[0].point_id,
                state.route.points[1].point_id,
            )
        };
        assert_eq!(basis.cargos[0].pickup_point_id, Some(expected_pickup));
        assert_eq!(basis.cargos[0].unload_point_id, Some(expected_unload));
        let imported_state = imported.state();
        assert_eq!(imported_state.route_points.len(), 2);
        assert!(imported_state.route_geometry.is_none());

        let _ = fs::remove_file(&package);
        let _ = fs::remove_dir_all(&imported_path);
        let _ = fs::remove_file(journal.with_extension("operator-id.bin"));
        let _ = fs::remove_file(journal);
    }

    #[test]
    fn recovery_ignores_only_an_incomplete_final_record() {
        let path = unique_journal("truncated-tail");
        let service = PlannerDesktopService::open(path.clone()).expect("open journal");
        let expected = service
            .add_point(point("Committed", 49.8393, 24.0296))
            .expect("point");
        drop(service);

        let mut file = OpenOptions::new()
            .append(true)
            .open(&path)
            .expect("open tail");
        file.write_all(br#"{"schema":1,"event":{"type":"add_point""#)
            .expect("write partial tail");
        file.sync_data().expect("sync partial tail");
        drop(file);

        let recovered = PlannerDesktopService::open(path.clone()).expect("recover");
        let view = recovered.status().expect("status");
        assert_eq!(view, expected);

        // What is added after the recovery survives the next start too.
        let continued = recovered
            .add_point(point("After the crash", 49.8430, 24.0360))
            .expect("next point");
        drop(recovered);
        let again = PlannerDesktopService::open(path.clone()).expect("open again");
        assert_eq!(again.status().expect("status"), continued);

        let _ = fs::remove_file(path);
    }

    #[test]
    fn trips_of_two_planners_differ_and_an_older_export_keeps_its_trip() {
        let route = route_id(1);
        let first = OperatorId::from_bytes(id_bytes(0x4f, 0x1122_3344)).expect("operator");
        let second = OperatorId::from_bytes(id_bytes(0x4f, 0x1122_3345)).expect("operator");
        assert_ne!(trip_id_bytes(route, first), trip_id_bytes(route, second));
        assert_ne!(
            trip_id_bytes(route, first),
            trip_id_bytes(route_id(2), first)
        );

        // A record as 0.9.1 wrote it.
        let record: PlannerDraftEvent = serde_json::from_str(
            r#"{"type":"exported_package","trip_version":1,"working_route_revision":1}"#,
        )
        .expect("older record");
        let mut state = PlannerState::default();
        apply_event(&mut state, &record).expect("applied");
        assert_eq!(
            state.exported_trip,
            Some(legacy_trip_id_bytes(state.route.working_route_id))
        );
    }
}
