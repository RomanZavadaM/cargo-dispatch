//! The trip package section as it is kept between starts: every field as typed.

use crate::CargoDraft;
use cargo_dispatch_planner_ui_contracts::{CargoRowDraft, FiguresDraft, PackageDraft};

pub(crate) fn snapshot(
    vehicle_type: &str,
    cargos: &[CargoDraft],
    next_cargo_row: u64,
    figures: FiguresDraft,
) -> PackageDraft {
    PackageDraft {
        vehicle_type: vehicle_type.to_owned(),
        cargos: cargos
            .iter()
            .map(|row| CargoRowDraft {
                row_id: row.row_id,
                title: row.title.clone(),
                weight_kg: row.weight_kg.clone(),
                pallets: row.pallets.clone(),
                pickup_point_id: row.pickup_point_id.clone(),
                unload_point_id: row.unload_point_id.clone(),
            })
            .collect(),
        next_cargo_row,
        figures,
    }
}

/// The saved rows and the number the next added row receives.
pub(crate) fn cargo_rows(draft: &PackageDraft) -> (Vec<CargoDraft>, u64) {
    let rows: Vec<CargoDraft> = draft
        .cargos
        .iter()
        .map(|row| CargoDraft {
            row_id: row.row_id,
            title: row.title.clone(),
            weight_kg: row.weight_kg.clone(),
            pallets: row.pallets.clone(),
            pickup_point_id: row.pickup_point_id.clone(),
            unload_point_id: row.unload_point_id.clone(),
        })
        .collect();
    let after_last = rows.iter().map(|row| row.row_id).max().unwrap_or(0) + 1;
    (rows, draft.next_cargo_row.max(after_last))
}
