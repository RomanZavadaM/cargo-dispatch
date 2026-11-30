#![forbid(unsafe_code)]

mod external;
mod input;
mod places;
mod planning;
mod problems;
pub use external::{
    FigureDraft, FiguresDraft, GOOGLE_POINT_LIMIT, MapLinkError, MapService, OpenRouteInput,
    OpenedRoute, RouteLine, parse_distance_km, parse_drive_minutes,
};
pub use input::{
    INPUT_SCHEMA, INPUT_SCHEMA_VERSION, InputCargo, InputOrder, InputPlace, InputProblem,
    InputProblemKind, InputVehicle, Money, OLDER_INPUT_SCHEMA_VERSION, PlanningInput, parse_moment,
    validate_input,
};
pub use places::{PastedPlace, PlaceInput, PlaceView, read_pasted_place};
pub use planning::{
    AppliedPlanView, ApplyPlanInput, CargoRowDraft, PackageDraft, PlanKind, PlanProposalSetView,
    PlanProposalView, PlanStopAction, PlanStopRef, PlanStopView, PlanningStateView, ProposeInput,
    SkipReason, SkippedOrder, UpdatePlanningInput, VehicleType, VehicleTypeName,
};
pub use problems::{ProblemKind, classify_problem, localize_problem};

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct PlannerPointInput {
    pub title: String,
    pub latitude: f64,
    pub longitude: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct PlannerPointView {
    pub point_id: String,
    pub sequence: usize,
    pub title: String,
    pub latitude: f64,
    pub longitude: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct PlannerRouteView {
    pub working_route_id: String,
    pub revision: u64,
    pub state: String,
    pub points: Vec<PlannerPointView>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PointActionInput {
    pub point_id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ReorderPointsInput {
    pub point_ids: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PlannerPackageCargoInput {
    pub row_id: u64,
    pub title: String,
    pub weight_kg: Option<u32>,
    pub pallets: Option<u16>,
    pub pickup_point_id: Option<String>,
    pub unload_point_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct PlannerPackageExportInput {
    pub path: String,
    pub vehicle_type: String,
    pub cargos: Vec<PlannerPackageCargoInput>,
    /// Kilometres and time as typed; the service decides what the package gets.
    #[serde(default)]
    pub figures: FiguresDraft,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PlannerPackageExportResult {
    /// The road line from a file went into the package.
    pub line_included: bool,
    pub path: String,
    pub trip_id: String,
    pub trip_version: u64,
    pub schema_major: u16,
    pub schema_minor: u16,
    pub point_count: usize,
    pub cargo_count: usize,
    /// The distance written into the package.
    pub distance_m: Option<u32>,
    /// Typed by the operator; otherwise measured in straight lines.
    pub distance_typed: bool,
    pub drive_minutes: Option<u32>,
    /// A typed value belongs to another version of the route and was not used.
    pub typed_left_out: bool,
}
