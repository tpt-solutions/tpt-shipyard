//! Python bindings for tpt-shipyard (review 7H roadmap: PyO3 bindings,
//! first slice).
//!
//! Two entry points: a construction digital twin
//! ([`DigitalTwin`] — load a project JSON, drive the build phases,
//! read the weight report) and a prismatic hull form
//! ([`HullForm`] — hydrostatics and intact GZ curves; [`OffsetsHull`] — the
//! same from a real offsets table). Errors surface
//! as `ValueError` with the engine's message. Every numeric argument is
//! validated at the boundary: NaN and infinite values are rejected with a
//! `ValueError`, never passed into the engine.
//!
//! Returned dicts are built in a fixed key order (Python dicts keep
//! insertion order), so output is deterministic run to run.
//!
#![allow(clippy::useless_conversion)]
// pyo3's #[pymethods] wrapper appends an `.into()` on the already-
// correct PyResult return, which clippy's useless_conversion flags
// inside the macro expansion (pyo3 0.22 + clippy 1.98) — not ours.

//! ```python
//! import tpt_yard_py
//! twin = tpt_yard_py.DigitalTwin.from_project_json(open("project.json").read())
//! twin.add_weight_item(1, "hull block", "hull", 120000.0, 40.0, 0.0, 6.0, installed_by=1)
//! twin.advance_phase(1)
//! report = twin.weight_report()
//! print(report["total_weight_kg"])
//! ```

use std::collections::HashMap;

use pyo3::exceptions::PyValueError;
use pyo3::prelude::*;
use pyo3::types::{PyDict, PyList};

/// Largest Monte Carlo sample count accepted by `Scheduler.monte_carlo_risk`.
const MAX_SAMPLES: u32 = 1_000_000;
/// Largest number of GZ points a single curve request may produce.
const MAX_CURVE_POINTS: f64 = 100_000.0;

/// Activity tuple as passed from Python: `(id, duration_h, dep_ids,
/// resources)` with resources as `(kind_name, capacity)` pairs.
type PyActivity = (u64, f64, Vec<u64>, Vec<(String, f64)>);
/// Levelled-schedule return: `(makespan_h, order_ids, peaks, notes)`.
type PyLevelled = (f64, Vec<u64>, Vec<(String, f64)>, Vec<String>);

fn value_err(msg: impl Into<String>) -> PyErr {
    PyValueError::new_err(msg.into())
}

/// A finite number, or a `ValueError` naming the argument.
fn finite(name: &str, v: f64) -> PyResult<f64> {
    if v.is_finite() {
        Ok(v)
    } else {
        Err(value_err(format!("{name} must be a finite number")))
    }
}

/// A finite number greater than zero.
fn positive(name: &str, v: f64) -> PyResult<f64> {
    if v.is_finite() && v > 0.0 {
        Ok(v)
    } else {
        Err(value_err(format!(
            "{name} must be a finite number greater than zero"
        )))
    }
}

/// A finite number greater than or equal to zero.
fn non_negative(name: &str, v: f64) -> PyResult<f64> {
    if v.is_finite() && v >= 0.0 {
        Ok(v)
    } else {
        Err(value_err(format!(
            "{name} must be a finite, non-negative number"
        )))
    }
}

/// A coefficient in `(0, 1]`.
fn coefficient(name: &str, v: f64) -> PyResult<f64> {
    if v.is_finite() && v > 0.0 && v <= 1.0 {
        Ok(v)
    } else {
        Err(value_err(format!(
            "{name} must be a finite number in (0, 1]"
        )))
    }
}

/// Builds a dict with the keys in the given order.
fn ordered_dict<'py>(py: Python<'py>, items: &[(&str, f64)]) -> PyResult<Bound<'py, PyDict>> {
    let d = PyDict::new_bound(py);
    for (k, v) in items {
        d.set_item(*k, *v)?;
    }
    Ok(d)
}

/// Validates a GZ-curve request shared by both hull types.
fn check_curve_request(draft_m: f64, kg_m: f64, to_deg: f64, step_deg: f64) -> PyResult<()> {
    positive("draft_m", draft_m)?;
    finite("kg_m", kg_m)?;
    if !(to_deg.is_finite() && to_deg > 0.0 && to_deg <= 180.0) {
        return Err(value_err("to_deg must be a finite number in (0, 180]"));
    }
    positive("step_deg", step_deg)?;
    if to_deg / step_deg > MAX_CURVE_POINTS {
        return Err(value_err(format!(
            "to_deg / step_deg must not exceed {MAX_CURVE_POINTS} points"
        )));
    }
    Ok(())
}

fn status_from_name(name: &str) -> PyResult<tpt_yard_weight::ItemStatus> {
    use tpt_yard_weight::ItemStatus as S;
    match name {
        "design" => Ok(S::Design),
        "ordered" => Ok(S::Ordered),
        "received" => Ok(S::Received),
        "installed" => Ok(S::Installed),
        "replaced" => Ok(S::Replaced),
        other => Err(value_err(format!(
            "unknown status '{other}' (use design|ordered|received|installed|replaced)"
        ))),
    }
}

fn status_name(s: tpt_yard_weight::ItemStatus) -> &'static str {
    use tpt_yard_weight::ItemStatus as S;
    match s {
        S::Design => "design",
        S::Ordered => "ordered",
        S::Received => "received",
        S::Installed => "installed",
        S::Replaced => "replaced",
    }
}

/// A construction digital twin over a vessel project.
#[pyclass]
struct DigitalTwin {
    inner: tpt_yard_digital_twin::DigitalTwin,
}

#[pymethods]
impl DigitalTwin {
    /// Loads a twin from a vessel-project JSON document (the strict
    /// engine loader — inconsistent files are rejected, not defaulted).
    ///
    /// A project file carries phases and activities but no weight items
    /// and no support condition, so the twin starts with an empty weight
    /// model and `floating` support. Add the real data with
    /// `add_weight_item` and `set_support`, or restore a complete twin
    /// from `to_json()` output with `from_twin_json`.
    #[staticmethod]
    fn from_project_json(project_json: &str) -> PyResult<Self> {
        let value = tpt_yard_core::json::Value::parse(project_json)
            .map_err(|e| PyValueError::new_err(e.to_string()))?;
        let project = tpt_yard_core::VesselProject::from_json_value(&value)
            .map_err(|e| PyValueError::new_err(e.to_string()))?;
        Ok(Self {
            inner: tpt_yard_digital_twin::DigitalTwin::new(project),
        })
    }

    /// Restores a twin from a document written by `to_json()`: project,
    /// weight model (with its install wiring) and build progress. The
    /// support condition is not part of the persisted state; the restored
    /// twin is `floating` until `set_support` is called again.
    #[staticmethod]
    fn from_twin_json(twin_json: &str) -> PyResult<Self> {
        let value = tpt_yard_core::json::Value::parse(twin_json)
            .map_err(|e| PyValueError::new_err(e.to_string()))?;
        let inner = tpt_yard_digital_twin::DigitalTwin::from_json_value(&value)
            .map_err(|e| PyValueError::new_err(e.to_string()))?;
        Ok(Self { inner })
    }

    /// Adds a weight item. `installed_by` is the activity id whose
    /// completion installs the item (so `advance_phase` moves its weight
    /// from predicted to as-built). `status` is one of
    /// `design|ordered|received|installed|replaced`.
    #[pyo3(signature = (id, name, group, weight_kg, cog_x_m, cog_y_m, cog_z_m, status="design", margin_pct=0.0, installed_by=None))]
    #[allow(clippy::too_many_arguments)]
    fn add_weight_item(
        &mut self,
        id: u64,
        name: &str,
        group: &str,
        weight_kg: f64,
        cog_x_m: f64,
        cog_y_m: f64,
        cog_z_m: f64,
        status: &str,
        margin_pct: f64,
        installed_by: Option<u64>,
    ) -> PyResult<()> {
        non_negative("weight_kg", weight_kg)?;
        finite("cog_x_m", cog_x_m)?;
        finite("cog_y_m", cog_y_m)?;
        finite("cog_z_m", cog_z_m)?;
        non_negative("margin_pct", margin_pct)?;
        let item = tpt_yard_weight::WeightItem {
            id: tpt_yard_core::ItemId(id),
            name: name.to_string(),
            group: group.to_string(),
            weight_kg,
            cog: tpt_yard_core::Vector3::new(cog_x_m, cog_y_m, cog_z_m),
            status: status_from_name(status)?,
            margin_pct,
            installed_by: installed_by.map(tpt_yard_core::ActivityId),
        };
        self.inner
            .weight_model
            .add_item(item)
            .map_err(|e| PyValueError::new_err(e.to_string()))
    }

    /// The weight items as a list of dicts (fixed key order).
    fn weight_items<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyList>> {
        let list = PyList::empty_bound(py);
        for i in &self.inner.weight_model.items {
            let d = PyDict::new_bound(py);
            d.set_item("id", i.id.0)?;
            d.set_item("name", &i.name)?;
            d.set_item("group", &i.group)?;
            d.set_item("weight_kg", i.weight_kg)?;
            d.set_item("cog_x_m", i.cog.x)?;
            d.set_item("cog_y_m", i.cog.y)?;
            d.set_item("cog_z_m", i.cog.z)?;
            d.set_item("status", status_name(i.status))?;
            d.set_item("margin_pct", i.margin_pct)?;
            d.set_item("installed_by", i.installed_by.map(|a| a.0))?;
            list.append(d)?;
        }
        Ok(list)
    }

    /// Sets how the incomplete structure is supported: `floating` (no
    /// tipping check), `orbital`, `keel_blocks` (`positions` = list of
    /// `(x_m, y_m)` block points, at least two) or `slipway`
    /// (`fore_poppet_x_m`, `aft_way_x_m`).
    #[pyo3(signature = (kind, positions=None, fore_poppet_x_m=None, aft_way_x_m=None))]
    fn set_support(
        &mut self,
        kind: &str,
        positions: Option<Vec<(f64, f64)>>,
        fore_poppet_x_m: Option<f64>,
        aft_way_x_m: Option<f64>,
    ) -> PyResult<()> {
        use tpt_yard_digital_twin::SupportCondition as S;
        self.inner.support_condition = match kind {
            "floating" => S::Floating,
            "orbital" => S::Orbital,
            "keel_blocks" => {
                let pts = positions
                    .ok_or_else(|| value_err("keel_blocks needs positions=[(x_m, y_m), ...]"))?;
                if pts.len() < 2 {
                    return Err(value_err("keel_blocks needs at least two positions"));
                }
                let mut v = Vec::with_capacity(pts.len());
                for (x, y) in pts {
                    v.push(tpt_yard_core::Vector3::new(
                        finite("position x", x)?,
                        finite("position y", y)?,
                        0.0,
                    ));
                }
                S::KeelBlocks { positions: v }
            }
            "slipway" => {
                let fore = fore_poppet_x_m
                    .ok_or_else(|| value_err("slipway needs fore_poppet_x_m and aft_way_x_m"))?;
                let aft = aft_way_x_m
                    .ok_or_else(|| value_err("slipway needs fore_poppet_x_m and aft_way_x_m"))?;
                S::Slipway {
                    fore_poppet_x: finite("fore_poppet_x_m", fore)?,
                    aft_way_x: finite("aft_way_x_m", aft)?,
                }
            }
            other => {
                return Err(value_err(format!(
                    "unknown support '{other}' (use floating|orbital|keel_blocks|slipway)"
                )))
            }
        };
        Ok(())
    }

    /// Completes `activity_id` and advances the build phase when its
    /// phase is finished. Activities ahead of the current phase are
    /// rejected by the engine.
    fn advance_phase(&mut self, activity_id: u64) -> PyResult<()> {
        self.inner
            .advance_phase(&tpt_yard_core::ActivityId(activity_id))
            .map_err(|e| PyValueError::new_err(e.to_string()))
    }

    /// The twin state as a JSON document; `from_twin_json` restores it
    /// (project, weight model and progress; not the support condition).
    fn to_json(&self) -> PyResult<String> {
        Ok(self
            .inner
            .to_json()
            .map_err(|e| PyValueError::new_err(e.to_string()))?
            .to_string_compact())
    }

    /// The weight report: total/installed/design weights, deviation,
    /// margin and centre of gravity of the best-estimate total.
    fn weight_report<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyDict>> {
        let r = self.inner.weight_model.weight_report();
        ordered_dict(
            py,
            &[
                ("total_weight_kg", r.total_weight_kg),
                ("installed_weight_kg", r.installed_weight_kg),
                ("design_weight_kg", r.design_weight_kg),
                ("deviation_kg", r.deviation_kg),
                ("margin_kg", r.margin_kg),
                ("cog_x_m", r.cog.x),
                ("cog_y_m", r.cog.y),
                ("cog_z_m", r.cog.z),
            ],
        )
    }

    /// The structural support check of the installed state: `passed`,
    /// `longitudinal_margin`, `weight_kg`, `reactions` (name to kN) and
    /// `notes`.
    fn structural_check<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyDict>> {
        let c = self.inner.structural_check();
        let d = PyDict::new_bound(py);
        d.set_item("passed", c.passed)?;
        d.set_item("longitudinal_margin", c.longitudinal_margin)?;
        d.set_item("weight_kg", c.weight_kg)?;
        let reactions = PyDict::new_bound(py);
        for (name, kn) in &c.reactions_kn {
            reactions.set_item(name, *kn)?;
        }
        d.set_item("reactions", reactions)?;
        d.set_item("notes", &c.notes)?;
        Ok(d)
    }
}

/// A prismatic hull form for hydrostatics and intact stability.
#[pyclass]
struct HullForm {
    inner: tpt_yard_hydrostatics::HullForm,
}

fn hydrostatics_dict<'py>(
    py: Python<'py>,
    h: &tpt_yard_hydrostatics::Hydrostatics,
) -> PyResult<Bound<'py, PyDict>> {
    ordered_dict(
        py,
        &[
            ("draft_m", h.draft_m),
            ("displacement_t", h.displacement_t),
            ("kb_m", h.kb_m),
            ("km_m", h.km_m),
            ("tpc_t_cm", h.tpc_t_cm),
            ("mct1cm_tm_cm", h.mct1cm_tm_cm),
            ("waterplane_area_m2", h.waterplane_area_m2),
        ],
    )
}

fn imo_dict<'py>(
    py: Python<'py>,
    v: &tpt_yard_hydrostatics::ImoVerdict,
) -> PyResult<Bound<'py, PyDict>> {
    ordered_dict(
        py,
        &[
            ("passed", if v.passed { 1.0 } else { 0.0 }),
            ("area_to_30_deg_mrad", v.area_to_30_deg),
            ("area_to_40_deg_mrad", v.area_to_40_deg),
            ("max_gz_heel_deg", v.max_gz_heel_deg),
            ("max_gz_m", v.max_gz_m),
            ("gm_corrected_m", v.gm_corrected_m),
        ],
    )
}

#[pymethods]
impl HullForm {
    /// Creates a hull from its principal dimensions: length and beam
    /// overall (positive, finite) and the block and waterplane
    /// coefficients (each in `(0, 1]`). Raises `ValueError` otherwise.
    #[new]
    #[pyo3(signature = (loa_m, boa_m, cb, cwp))]
    fn new(loa_m: f64, boa_m: f64, cb: f64, cwp: f64) -> PyResult<Self> {
        Ok(Self {
            inner: tpt_yard_hydrostatics::HullForm {
                loa_m: positive("loa_m", loa_m)?,
                boa_m: positive("boa_m", boa_m)?,
                cb: coefficient("cb", cb)?,
                cwp: coefficient("cwp", cwp)?,
            },
        })
    }

    /// Hydrostatics at a draft: displacement, KB, KM, TPC, MCT1cm and
    /// the waterplane area, keyed by name.
    fn hydrostatics<'py>(&self, py: Python<'py>, draft_m: f64) -> PyResult<Bound<'py, PyDict>> {
        positive("draft_m", draft_m)?;
        hydrostatics_dict(py, &self.inner.hydrostatics(draft_m))
    }

    /// The wall-sided GZ curve from 0 to `to_deg` with the
    /// free-surface correction: a list of `(heel_deg, gz_m)` pairs.
    fn gz_curve(&self, draft_m: f64, kg_m: f64, to_deg: f64) -> PyResult<Vec<(f64, f64)>> {
        check_curve_request(draft_m, kg_m, to_deg, 10.0)?;
        let loading = tpt_yard_hydrostatics::LoadingCondition::new(draft_m, kg_m);
        Ok(self
            .inner
            .gz_curve(loading, to_deg)
            .points
            .iter()
            .map(|p| (p.heel_deg, p.gz_m))
            .collect())
    }

    /// The IMO 2008 IS Code general-criteria verdict at a draft:
    /// `passed` plus each criterion value.
    fn imo_2008_check<'py>(
        &self,
        py: Python<'py>,
        draft_m: f64,
        kg_m: f64,
    ) -> PyResult<Bound<'py, PyDict>> {
        check_curve_request(draft_m, kg_m, 80.0, 10.0)?;
        let loading = tpt_yard_hydrostatics::LoadingCondition::new(draft_m, kg_m);
        let gz = self.inner.gz_curve(loading, 80.0);
        let v = self.inner.imo_2008_general(&gz, draft_m);
        imo_dict(py, &v)
    }
}

/// A hull defined by an offsets table (the lines-plan form behind
/// `tpt-yard stability`): hydrostatics, exact cross-curve GZ curves and the
/// IMO 2008 criteria for a real hull form rather than a prismatic screen.
#[pyclass]
struct OffsetsHull {
    inner: tpt_yard_hydrostatics::Bonjean,
}

#[pymethods]
impl OffsetsHull {
    /// Parses an offsets CSV (`station_x_m, draft_m, half_breadth_m`; see
    /// `schemas/hull-offsets.table-schema.json`).
    #[staticmethod]
    fn from_csv(text: &str) -> PyResult<Self> {
        let inner =
            tpt_yard_hydrostatics::parse_offsets_csv(text).map_err(PyValueError::new_err)?;
        Ok(Self { inner })
    }

    /// Reads an offsets CSV file.
    #[staticmethod]
    fn from_csv_file(path: &str) -> PyResult<Self> {
        let text = std::fs::read_to_string(path)
            .map_err(|e| PyValueError::new_err(format!("reading {path}: {e}")))?;
        Self::from_csv(&text)
    }

    /// Hydrostatics at an upright even-keel draft, keyed by name.
    fn hydrostatics<'py>(&self, py: Python<'py>, draft_m: f64) -> PyResult<Bound<'py, PyDict>> {
        positive("draft_m", draft_m)?;
        let h = self.inner.hydrostatics(draft_m).ok_or_else(|| {
            PyValueError::new_err("the draft must be positive and within the offsets table")
        })?;
        ordered_dict(
            py,
            &[
                ("draft_m", h.draft_m),
                ("displacement_t", h.displacement_t),
                ("kb_m", h.kb_m),
                ("km_m", h.km_m),
                ("lcb_m", h.lcb_m),
                ("lcf_m", h.lcf_m),
                ("tpc_t_cm", h.tpc_t_cm),
                ("mct1cm_tm_cm", h.mct1cm_tm_cm),
                ("waterplane_area_m2", h.waterplane_area_m2),
            ],
        )
    }

    /// The GZ curve from 0 to `to_deg` (every `step_deg`) as
    /// `(heel_deg, gz_m)` pairs.
    #[pyo3(signature = (draft_m, kg_m, to_deg=60.0, step_deg=5.0, free_surface_moment_tm=0.0))]
    fn gz_curve(
        &self,
        draft_m: f64,
        kg_m: f64,
        to_deg: f64,
        step_deg: f64,
        free_surface_moment_tm: f64,
    ) -> PyResult<Vec<(f64, f64)>> {
        Ok(self
            .curve(draft_m, kg_m, to_deg, step_deg, free_surface_moment_tm)?
            .points
            .iter()
            .map(|p| (p.heel_deg, p.gz_m))
            .collect())
    }

    /// The IMO 2008 IS Code general criteria for a loading: `passed`
    /// (1.0/0.0) plus each criterion value.
    #[pyo3(signature = (draft_m, kg_m, free_surface_moment_tm=0.0))]
    fn imo_2008_check<'py>(
        &self,
        py: Python<'py>,
        draft_m: f64,
        kg_m: f64,
        free_surface_moment_tm: f64,
    ) -> PyResult<Bound<'py, PyDict>> {
        let gz = self.curve(draft_m, kg_m, 60.0, 1.0, free_surface_moment_tm)?;
        let v = tpt_yard_hydrostatics::imo_2008_general_criteria(&gz);
        imo_dict(py, &v)
    }
}

impl OffsetsHull {
    fn curve(
        &self,
        draft_m: f64,
        kg_m: f64,
        to_deg: f64,
        step_deg: f64,
        fsm: f64,
    ) -> PyResult<tpt_yard_hydrostatics::GzCurve> {
        check_curve_request(draft_m, kg_m, to_deg, step_deg)?;
        if !(fsm.is_finite() && fsm >= 0.0) {
            return Err(PyValueError::new_err(
                "the free-surface moment must be a non-negative number",
            ));
        }
        let loading =
            tpt_yard_hydrostatics::LoadingCondition::new(draft_m, kg_m).with_free_surface_tm(fsm);
        self.inner
            .gz_curve(loading, to_deg, step_deg)
            .ok_or_else(|| {
                PyValueError::new_err(
                    "no GZ curve: check the draft is within the table and 0 < step, to_deg <= 180",
                )
            })
    }
}

/// A construction scheduler over an activity network (review 7H: the
/// planning bindings). Activities come as `(id, duration_h, dep_ids,
/// resources)` tuples with resources as `(kind, capacity)` pairs using
/// the kind names `crane|workshop|drydock|welding|robot|crew|transport`.
#[pyclass]
struct Scheduler {
    inner: tpt_yard_scheduling::ShipyardScheduler,
}

fn resource_kind(name: &str) -> Option<tpt_yard_core::ResourceKind> {
    match name {
        "crane" => Some(tpt_yard_core::ResourceKind::Crane),
        "workshop" => Some(tpt_yard_core::ResourceKind::Workshop),
        "drydock" => Some(tpt_yard_core::ResourceKind::Drydock),
        "welding" => Some(tpt_yard_core::ResourceKind::WeldingStation),
        "robot" => Some(tpt_yard_core::ResourceKind::Robot),
        "crew" => Some(tpt_yard_core::ResourceKind::Crew),
        "transport" => Some(tpt_yard_core::ResourceKind::Transport),
        _ => None,
    }
}

fn kind_name(k: tpt_yard_core::ResourceKind) -> &'static str {
    tpt_yard_scheduling::resource_kind_name(k)
}

#[pymethods]
impl Scheduler {
    /// Raises `ValueError` for a NaN, infinite or negative duration or
    /// resource capacity, or an unknown resource kind.
    #[new]
    fn new(activities: Vec<PyActivity>) -> PyResult<Self> {
        let acts = activities
            .iter()
            .map(|(id, duration, deps, resources)| {
                non_negative(&format!("duration of activity {id}"), *duration)?;
                let resources = resources
                    .iter()
                    .map(|(kind_name, capacity)| {
                        let kind = resource_kind(kind_name).ok_or_else(|| {
                            PyValueError::new_err(format!(
                                "unknown resource kind '{kind_name}' (use crane|workshop|drydock|welding|robot|crew|transport)"
                            ))
                        })?;
                        non_negative(&format!("capacity of '{kind_name}'"), *capacity)?;
                        Ok(tpt_yard_core::Resource {
                            name: kind_name.clone(),
                            kind,
                            capacity: *capacity,
                        })
                    })
                    .collect::<PyResult<Vec<_>>>()?;
                Ok(tpt_yard_core::AssemblyActivity::new(
                    tpt_yard_core::ActivityId(*id),
                    format!("activity {id}"),
                    tpt_yard_core::ActivityType::JoinBlock,
                    *duration,
                )
                .with_dependencies(&deps.iter().map(|d| tpt_yard_core::ActivityId(*d)).collect::<Vec<_>>())
                .with_resources(resources))
            })
            .collect::<PyResult<Vec<_>>>()?;
        Ok(Self {
            inner: tpt_yard_scheduling::ShipyardScheduler::new(acts),
        })
    }

    /// The zero-float critical path as activity ids.
    fn critical_path(&self) -> PyResult<Vec<u64>> {
        Ok(self
            .inner
            .critical_path()
            .map_err(|e| PyValueError::new_err(e.to_string()))?
            .into_iter()
            .map(|a| a.0)
            .collect())
    }

    /// Schedules under an objective named `min_duration|min_crane|min_cost|
    /// max_parallel|min_drydock`: returns `(makespan_h, order_ids,
    /// dock_occupancy_h)`.
    fn optimize(&self, objective: &str) -> PyResult<(f64, Vec<u64>, Option<f64>)> {
        use tpt_yard_scheduling::ScheduleObjective as O;
        let objective = match objective {
            "min_duration" => O::MinimizeDuration,
            "min_crane" => O::MinimizeCraneUsage,
            "min_cost" => O::MinimizeCost,
            "max_parallel" => O::MaximizeParallelism,
            "min_drydock" => O::MinimizeDrydockTime,
            other => {
                return Err(PyValueError::new_err(format!(
                    "unknown objective '{other}'"
                )))
            }
        };
        let r = self
            .inner
            .optimize_sequence(objective)
            .map_err(|e| PyValueError::new_err(e.to_string()))?;
        Ok((
            r.makespan_hours,
            r.order.iter().map(|a| a.0).collect(),
            r.dock_occupancy_h,
        ))
    }

    /// Capacity-aware resource levelling: `limits` maps kind names to
    /// yard-wide capacities. Returns `(makespan_h, order_ids, peaks,
    /// notes)`.
    fn resource_leveling_with_limits(&self, limits: HashMap<String, f64>) -> PyResult<PyLevelled> {
        let mut limit_kinds = std::collections::BTreeMap::new();
        for (name, value) in &limits {
            let kind = resource_kind(name)
                .ok_or_else(|| PyValueError::new_err(format!("unknown resource kind '{name}'")))?;
            non_negative(&format!("limit for '{name}'"), *value)?;
            limit_kinds.insert(kind, *value);
        }
        let r = self
            .inner
            .resource_leveling_with_limits(&limit_kinds)
            .map_err(|e| PyValueError::new_err(e.to_string()))?;
        Ok((
            r.makespan_hours,
            r.order.iter().map(|a| a.0).collect(),
            r.peak_resource_use
                .iter()
                .map(|(k, v)| (kind_name(*k).to_string(), *v))
                .collect(),
            r.notes,
        ))
    }

    /// Monte Carlo schedule risk with triangular duration uncertainty:
    /// returns `(p50_h, p90_h, mean_h)`; seed-deterministic.
    /// `uncertainty_frac` must be finite and non-negative and `samples`
    /// between 1 and 1,000,000 (`ValueError` otherwise).
    fn monte_carlo_risk(
        &self,
        uncertainty_frac: f64,
        samples: u32,
        seed: u64,
    ) -> PyResult<(f64, f64, f64)> {
        non_negative("uncertainty_frac", uncertainty_frac)?;
        if samples == 0 || samples > MAX_SAMPLES {
            return Err(value_err(format!(
                "samples must be between 1 and {MAX_SAMPLES}, got {samples}"
            )));
        }
        let r = self
            .inner
            .monte_carlo_risk(uncertainty_frac, samples, seed)
            .map_err(|e| PyValueError::new_err(e.to_string()))?;
        Ok((r.p50_makespan_h, r.p90_makespan_h, r.mean_makespan_h))
    }
}

/// The tpt-shipyard Python module.
#[pymodule]
fn tpt_yard_py(m: &Bound<'_, PyModule>) -> PyResult<()> {
    m.add_class::<DigitalTwin>()?;
    m.add_class::<HullForm>()?;
    m.add_class::<OffsetsHull>()?;
    m.add_class::<Scheduler>()?;
    Ok(())
}
