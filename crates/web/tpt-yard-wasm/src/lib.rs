//! WebAssembly bindings for interactive shipyard construction dashboards
//! (spec §7).
//!
//! The crate wraps the digital twin and the orbital assembly planner behind
//! `wasm-bindgen` façades so a browser can drive a build: advance phases,
//! read geometry for rendering, and pull weight/CoG and structural-check
//! reports as JSON.
//!
//! The façades hold no rendering state — the browser draws; the engine
//! computes. All methods are `#[wasm_bindgen]`-exported; the crate also
//! compiles and unit-tests on native targets (wasm-bindgen degrades to
//! plain Rust there).
//!
//! # Demo data versus real data
//!
//! [`WasmDigitalTwin::new`] loads a `VesselProject` JSON, which carries
//! phases and activities but **no weight items or support condition**. It
//! therefore builds a clearly **demo** twin: every activity gets an equal
//! share of the design weight at a synthetic centre of gravity along +X,
//! on four synthetic keel blocks. Its weight and structural reports are
//! illustrative and must not be read as engineering results. For real
//! data use [`WasmDigitalTwin::from_twin_json`], which restores a twin
//! saved with `DigitalTwin::to_json` (real weight items, wired installs).
//! Geometry is schematic in both cases (one box per completed activity).
//!
//! # Usage from JS (after `wasm-bindgen` bundling)
//!
//! ```js
//! try {
//!   const twin = new WasmDigitalTwin(projectJson); // demo twin; throws on bad JSON
//!   const r = twin.advance_next();      // AdvanceResult: Advanced | Complete | NotReady | Unsound | Error
//!   const ok = twin.advance_phase(1n);  // activity ids start at 1; u64 => BigInt
//!   const verts = twin.get_geometry();  // Float32Array, xyz triples
//!   const report = JSON.parse(twin.get_weight_report()); // non-finite numbers arrive as null
//! } catch (e) {
//!   // malformed input arrives as a catchable error, never a WASM abort
//! }
//! ```

use std::collections::HashSet;

use wasm_bindgen::prelude::*;

use tpt_yard_assembly::ActivityId;
use tpt_yard_core::json::Value;
#[allow(unused_imports)]
use tpt_yard_core::{ActivityType, AssemblyActivity, PhaseId};
use tpt_yard_core::{Geometry3D, ItemId, RobotId, Vector3, VesselProject};
use tpt_yard_digital_twin::{DigitalTwin, SupportCondition, TwinError};
use tpt_yard_weight::{ItemStatus, WeightItem, WeightModel};

/// Upper bound on the truss bays [`WasmOrbitalAssembly`] will build (the
/// constructor loops over bays, so an unbounded `u32` would let page
/// script exhaust memory).
pub const MAX_BAYS: u32 = 1_000;

/// Outcome of [`WasmDigitalTwin::advance_next`] (exported to JS as a
/// numeric enum).
#[wasm_bindgen]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AdvanceResult {
    /// One more activity was completed.
    Advanced = 0,
    /// Every activity is already complete; nothing to do.
    Complete = 1,
    /// Activities remain but none is ready (dependencies or phase gating).
    NotReady = 2,
    /// Every ready activity would leave the partial structure unsound.
    Unsound = 3,
    /// The twin reported an internal error (malformed plan or weights).
    Error = 4,
}

/// A construction digital twin driven from the browser.
#[wasm_bindgen]
pub struct WasmDigitalTwin {
    twin: DigitalTwin,
    /// Ordered activities across phases (drives the schematic geometry layout).
    activity_ids: Vec<ActivityId>,
}

impl WasmDigitalTwin {
    fn collect_activity_ids(twin: &DigitalTwin) -> Vec<ActivityId> {
        twin.vessel
            .build_phases
            .iter()
            .flat_map(|p| p.activities.iter().map(|a| a.id))
            .collect()
    }

    /// Builds the demo twin from a parsed project (see the crate docs).
    fn demo_from_project(mut project: VesselProject) -> Self {
        // One activity + weight item per erection step, laid out along +X.
        let n: usize = project
            .build_phases
            .iter()
            .map(|p| p.activities.len())
            .sum();
        let design_total: f64 = project
            .build_phases
            .iter()
            .map(|p| p.weight_state.design_kg)
            .sum();
        let per_block = if n > 0 { design_total / n as f64 } else { 0.0 };

        let mut weight = WeightModel::new(design_total, Vector3::ZERO);
        let mut activity_ids = Vec::with_capacity(n);
        let mut seq = 0usize;
        for phase in project.build_phases.iter_mut() {
            for act in phase.activities.iter_mut() {
                let aid = act.id;
                activity_ids.push(aid);
                // The loader guarantees finite, non-negative design
                // weights, so a demo item is always valid.
                let _ = weight.add_item(WeightItem {
                    id: ItemId(seq as u64 + 1),
                    name: act.name.clone(),
                    group: phase.name.clone(),
                    weight_kg: per_block,
                    cog: Vector3::new(seq as f64 * 10.0, 0.0, 5.0),
                    status: ItemStatus::Design,
                    margin_pct: 0.0,
                    installed_by: Some(aid),
                });
                seq += 1;
            }
        }

        let span = (n.max(1) as f64) * 10.0;
        let twin = DigitalTwin::with_weight_model(
            project,
            weight,
            SupportCondition::KeelBlocks {
                positions: vec![
                    Vector3::new(-span * 0.1, -4.0, 0.0),
                    Vector3::new(-span * 0.1, 4.0, 0.0),
                    Vector3::new(span * 1.1, -4.0, 0.0),
                    Vector3::new(span * 1.1, 4.0, 0.0),
                ],
            },
        );
        WasmDigitalTwin { twin, activity_ids }
    }

    fn demo_from_json(project_json: &str) -> Result<Self, String> {
        let project = VesselProject::from_json_str(project_json)
            .map_err(|e| format!("invalid project json: {e}"))?;
        Ok(Self::demo_from_project(project))
    }

    fn real_from_json(twin_json: &str) -> Result<Self, String> {
        let value = Value::parse(twin_json).map_err(|e| format!("invalid twin json: {e}"))?;
        let twin =
            DigitalTwin::from_json_value(&value).map_err(|e| format!("invalid twin state: {e}"))?;
        let activity_ids = Self::collect_activity_ids(&twin);
        Ok(WasmDigitalTwin { twin, activity_ids })
    }

    fn advance_next_impl(&mut self) -> AdvanceResult {
        let pending: Vec<ActivityId> = self
            .activity_ids
            .iter()
            .copied()
            .filter(|a| !self.twin.assembly_state.completed_activities.contains(a))
            .collect();
        if pending.is_empty() {
            return AdvanceResult::Complete;
        }
        // The first activity whose dependencies are done (and whose phase
        // has started): a non-topological listing order must not stall.
        let mut unsound = false;
        for id in pending {
            match self.twin.advance_phase(&id) {
                Ok(()) => return AdvanceResult::Advanced,
                Err(
                    TwinError::DependenciesNotComplete(_)
                    | TwinError::ActivityNotInCurrentPhase { .. },
                ) => {}
                Err(TwinError::UnsoundStructure(_)) => unsound = true,
                Err(_) => return AdvanceResult::Error,
            }
        }
        if unsound {
            AdvanceResult::Unsound
        } else {
            AdvanceResult::NotReady
        }
    }

    fn weight_report_value(&self) -> Value {
        let dev = self.twin.weight_deviation();
        let report = self.twin.weight_model().weight_report();
        // Dashboards track the *as-built* CoG; fall back to the best
        // estimate before anything is installed.
        let cog = self
            .twin
            .weight_model()
            .installed_centre_of_gravity()
            .unwrap_or(report.cog);
        let num = Value::Number;
        Value::Object(vec![
            ("installed_kg".into(), num(dev.as_built_installed_kg)),
            ("best_estimate_kg".into(), num(dev.best_estimate_kg)),
            ("design_kg".into(), num(dev.design_kg)),
            ("deviation_kg".into(), num(dev.deviation_kg)),
            (
                "cog".into(),
                Value::Array(vec![num(cog.x), num(cog.y), num(cog.z)]),
            ),
            ("completed".into(), num(self.completed_count() as f64)),
        ])
    }

    fn structural_check_value(&self) -> Value {
        let check = self.twin.structural_check();
        Value::Object(vec![
            ("passed".into(), Value::Bool(check.passed)),
            ("margin".into(), Value::Number(check.longitudinal_margin)),
            ("weight_kg".into(), Value::Number(check.weight_kg)),
            (
                "reactions".into(),
                Value::Object(
                    check
                        .reactions_kn
                        .iter()
                        .map(|(n, r)| (n.clone(), Value::Number(*r)))
                        .collect(),
                ),
            ),
            (
                "notes".into(),
                Value::Array(check.notes.iter().cloned().map(Value::String).collect()),
            ),
        ])
    }
}

#[wasm_bindgen]
impl WasmDigitalTwin {
    /// Loads a vessel project from JSON (the `VesselProject` schema) and
    /// builds a **demo** twin: a project file has no weight items, so one
    /// synthetic item per activity is created (design weight shared
    /// equally, centre of gravity at `index * 10` m along +X) on four
    /// synthetic keel blocks. The weight and structural reports of this
    /// twin are illustrative only; use
    /// [`WasmDigitalTwin::from_twin_json`] for real weight data.
    ///
    /// # Errors
    ///
    /// A `JsError` (thrown to JS) on malformed JSON.
    #[wasm_bindgen(constructor)]
    pub fn new(project_json: &str) -> Result<WasmDigitalTwin, JsError> {
        Self::demo_from_json(project_json).map_err(|e| JsError::new(&e))
    }

    /// Restores a **real** twin from a document written by
    /// `DigitalTwin::to_json` (project, weight model with real items and
    /// install wiring, and progress). The support condition is not part of
    /// the persisted state, so the restored twin is treated as afloat
    /// (no tipping check).
    ///
    /// # Errors
    ///
    /// A `JsError` on malformed or inconsistent twin JSON.
    pub fn from_twin_json(twin_json: &str) -> Result<WasmDigitalTwin, JsError> {
        Self::real_from_json(twin_json).map_err(|e| JsError::new(&e))
    }

    /// Advances construction by completing the first activity, in plan
    /// order, whose dependencies are complete. Distinguishes "all done",
    /// "nothing ready yet" and "would be unsound" (see [`AdvanceResult`]).
    pub fn advance_next(&mut self) -> AdvanceResult {
        self.advance_next_impl()
    }

    /// Completes a specific activity (ids start at 1; from JS pass a
    /// `BigInt`, e.g. `advance_phase(1n)`). Returns true on success.
    pub fn advance_phase(&mut self, activity: u64) -> bool {
        self.twin.advance_phase(&ActivityId(activity)).is_ok()
    }

    /// Number of completed activities.
    pub fn completed_count(&self) -> usize {
        self.twin.assembly_state.completed_activities.len()
    }

    /// Current phase id.
    pub fn current_phase(&self) -> u64 {
        self.twin.vessel.current_phase.0
    }

    /// Schematic geometry of the current build state as a flat vertex
    /// array (a `Float32Array` in JS): 3 floats (x, y, z) per vertex,
    /// metres. Each completed activity contributes one box in the plan
    /// layout; pair with [`WasmDigitalTwin::get_geometry_indices`].
    pub fn get_geometry(&self) -> Vec<f32> {
        self.build_geometry()
            .vertices
            .iter()
            .flat_map(|v| [v.x as f32, v.y as f32, v.z as f32])
            .collect()
    }

    /// Vertex indices of the geometry (flat, 3 per triangle), referencing
    /// the vertex buffer returned by [`WasmDigitalTwin::get_geometry`]
    /// (a `Uint32Array` in JS). These are the real box face indices
    /// (shared corners) — every index stays inside the buffer.
    pub fn get_geometry_indices(&self) -> Vec<u32> {
        self.build_geometry()
            .faces
            .iter()
            .flat_map(|f| [f[0], f[1], f[2]])
            .collect()
    }

    /// The schematic geometry: one box per completed activity, laid out
    /// along +X in plan order.
    fn build_geometry(&self) -> Geometry3D {
        let mut geometry = Geometry3D::new();
        let completed: HashSet<ActivityId> = self
            .twin
            .assembly_state
            .completed_activities
            .iter()
            .copied()
            .collect();
        for (i, aid) in self.activity_ids.iter().enumerate() {
            if !completed.contains(aid) {
                continue;
            }
            let mut block = Geometry3D::from_box(9.0, 8.0, 3.0);
            block.translate(Vector3::new(i as f64 * 10.0, 0.0, 1.5));
            geometry.merge(&block, Vector3::ZERO);
        }
        geometry
    }

    /// Weight and CoG report as a JSON string (non-finite numbers are
    /// emitted as `null`, so the string always parses).
    pub fn get_weight_report(&self) -> String {
        self.weight_report_value().to_string_compact()
    }

    /// Structural check result as a JSON string (valid JSON even for
    /// non-finite values, which become `null`).
    pub fn structural_check(&self) -> String {
        self.structural_check_value().to_string_compact()
    }
}

/// An orbital assembly sequence driven from the browser.
#[wasm_bindgen]
pub struct WasmOrbitalAssembly {
    inner: tpt_yard_orbital_assembly::OrbitalAssembly,
    state: tpt_yard_orbital_assembly::AssemblyState,
    next_step: usize,
}

impl WasmOrbitalAssembly {
    fn build(bays: u32) -> Result<Self, String> {
        if bays == 0 || bays > MAX_BAYS {
            return Err(format!("bays must be between 1 and {MAX_BAYS}, got {bays}"));
        }
        let mut inner = tpt_yard_orbital_assembly::OrbitalAssembly::new(
            tpt_yard_orbital_assembly::SpaceStructure::Truss {
                segments: bays,
                length_m: bays as f64 * 5.0,
            },
            tpt_yard_orbital_assembly::OrbitalParameters::default(),
        );
        for i in 1..=bays as u64 {
            inner.add_component(tpt_yard_orbital_assembly::ComponentSpec {
                id: tpt_yard_core::ComponentId(i),
                name: format!("bay {i}"),
                mass_kg: 500.0,
                dimensions: Vector3::new(5.0, 3.0, 3.0),
                target_position: Vector3::new(5.0 * i as f64 - 2.5, 0.0, 0.0),
            });
        }
        let robot = tpt_yard_robotic_assembly::RoboticArm::new(
            RobotId(1),
            vec![
                tpt_yard_robotic_assembly::Joint::revolute(-3.0, 3.0, 0.5),
                tpt_yard_robotic_assembly::Joint::revolute(-3.0, 3.0, 0.5),
            ],
            vec![4.0, 4.0],
            tpt_yard_robotic_assembly::EndEffector::Gripper { force_n: 400.0 },
        );
        inner.add_robot(robot);
        inner
            .plan_sequence()
            .map_err(|e| format!("assembly plan: {e}"))?;
        Ok(WasmOrbitalAssembly {
            inner,
            state: tpt_yard_orbital_assembly::AssemblyState::default(),
            next_step: 0,
        })
    }
}

#[wasm_bindgen]
impl WasmOrbitalAssembly {
    /// Builds a linear truss assembly of `bays` bays (1 to [`MAX_BAYS`])
    /// with one robot.
    ///
    /// # Errors
    ///
    /// A `JsError` if `bays` is 0 or above [`MAX_BAYS`], or if the default
    /// truss plan cannot be built.
    #[wasm_bindgen(constructor)]
    pub fn new(bays: u32) -> Result<WasmOrbitalAssembly, JsError> {
        Self::build(bays).map_err(|e| JsError::new(&e))
    }

    /// Simulates the next step of the sequence; returns false when the
    /// sequence is exhausted or the step violates constraints.
    ///
    /// # Errors
    ///
    /// A `JsError` (thrown to JS) if the step cannot be simulated at all
    /// (malformed sequence entry), instead of panicking inside the WASM
    /// boundary.
    pub fn simulate_next_step(&mut self) -> Result<bool, JsError> {
        let Some(step) = self.inner.assembly_sequence.get(self.next_step) else {
            return Ok(false);
        };
        let step = step.clone();
        let result = self
            .inner
            .simulate_step(&step, &self.state)
            .map_err(|e| JsError::new(&format!("step simulation failed: {e}")))?;
        if !result.ok {
            return Ok(false);
        }
        if matches!(
            step.action,
            tpt_yard_orbital_assembly::AssemblyAction::Release
        ) {
            self.state.installed_components.push(step.component);
        }
        self.state.completed_steps.push(step.id);
        self.next_step += 1;
        Ok(true)
    }

    /// Number of steps simulated so far.
    pub fn steps_done(&self) -> usize {
        self.next_step
    }

    /// Robot pose for visualisation: [x, y, z, yaw] of the first arm
    /// (a `Float32Array` in JS).
    pub fn get_robot_pose(&self) -> Vec<f32> {
        match self.inner.robots.first() {
            Some(robot) => {
                let p = robot.base;
                vec![
                    p.position.x as f32,
                    p.position.y as f32,
                    p.position.z as f32,
                    p.yaw_rad as f32,
                ]
            }
            None => vec![0.0, 0.0, 0.0, 0.0],
        }
    }

    /// Installed components as a flat [id, x, y, z, ...] array
    /// (a `Float32Array` in JS).
    pub fn get_installed(&self) -> Vec<f32> {
        self.state
            .installed_components
            .iter()
            .filter_map(|id| self.inner.components.iter().find(|c| c.id == *id))
            .flat_map(|c| {
                vec![
                    c.id.0 as f32,
                    c.target_position.x as f32,
                    c.target_position.y as f32,
                    c.target_position.z as f32,
                ]
            })
            .collect()
    }
}

// Native-side logic tests (wasm-bindgen compiles on native too).
#[cfg(test)]
mod tests {
    use super::*;
    use tpt_yard_core::ConstructionMethod;

    fn project_json_with(phases: Vec<tpt_yard_core::BuildPhase>) -> String {
        let project = VesselProject::new(
            tpt_yard_core::ProjectId(1),
            "WASM demo barge",
            tpt_yard_core::VesselType::Sea(tpt_yard_core::SeaVesselType::FishingVessel),
            ConstructionMethod::SeaDrydock,
            phases,
        )
        .unwrap();
        project.to_json().to_string_compact()
    }

    fn sample_project_json() -> String {
        let mut phase = tpt_yard_core::BuildPhase::new(PhaseId(1), "Erection", 4.0);
        for i in 1..=3u64 {
            let deps: Vec<ActivityId> = if i == 1 {
                vec![]
            } else {
                vec![ActivityId(i - 1)]
            };
            phase.activities.push(
                AssemblyActivity::new(
                    ActivityId(i),
                    format!("Erect block {i}"),
                    ActivityType::JoinBlock,
                    6.0,
                )
                .with_dependencies(&deps),
            );
        }
        phase.weight_state = tpt_yard_core::WeightState {
            design_kg: 3_000.0,
            installed_kg: 0.0,
        };
        project_json_with(vec![phase])
    }

    fn report_num(report: &str, key: &str) -> f64 {
        Value::parse(report)
            .expect("report must be valid JSON")
            .get(key)
            .and_then(|v| v.as_f64())
            .unwrap_or_else(|| panic!("missing {key} in {report}"))
    }

    #[test]
    fn twin_advances_and_reports() {
        let json = sample_project_json();
        let mut twin = WasmDigitalTwin::new(&json).unwrap();
        assert_eq!(twin.completed_count(), 0);
        assert_eq!(twin.advance_next(), AdvanceResult::Advanced);
        assert_eq!(twin.completed_count(), 1);
        assert_eq!(twin.current_phase(), 1); // single-phase project stays put

        let geometry = twin.get_geometry();
        // One box = 8 vertices = 24 floats.
        assert_eq!(geometry.len(), 24);
        let indices = twin.get_geometry_indices();
        assert_eq!(indices.len(), 36);
        // Regression (review 7A/A4): indices must reference the real face
        // table — every index inside the 8-vertex buffer.
        assert!(indices.iter().all(|i| (*i as usize) < 8), "{indices:?}");

        let report = twin.get_weight_report();
        assert_eq!(report_num(&report, "installed_kg"), 1000.0, "{report}");
        let check = twin.structural_check();
        assert!(check.contains("\"passed\":true"), "{check}");

        // Finish the build.
        assert_eq!(twin.advance_next(), AdvanceResult::Advanced);
        assert_eq!(twin.advance_next(), AdvanceResult::Advanced);
        assert_eq!(twin.advance_next(), AdvanceResult::Complete);
        assert_eq!(twin.completed_count(), 3);
    }

    #[test]
    fn specific_phase_advance_gated() {
        let json = sample_project_json();
        let mut twin = WasmDigitalTwin::new(&json).unwrap();
        // Activity 2 depends on 1: gated.
        assert!(!twin.advance_phase(2));
        assert!(twin.advance_phase(1));
        assert!(twin.advance_phase(2));
    }

    /// Regression (phase 8, 8B17): `advance_next` retried the first
    /// incomplete activity forever when the plan listed an activity before
    /// its dependency.
    #[test]
    fn advance_next_handles_non_topological_order() {
        let mut phase = tpt_yard_core::BuildPhase::new(PhaseId(1), "Erection", 4.0);
        // Activity 1 is listed first but depends on activity 2.
        phase.activities.push(
            AssemblyActivity::new(ActivityId(1), "late", ActivityType::JoinBlock, 6.0)
                .with_dependencies(&[ActivityId(2)]),
        );
        phase.activities.push(AssemblyActivity::new(
            ActivityId(2),
            "early",
            ActivityType::JoinBlock,
            6.0,
        ));
        let mut twin = WasmDigitalTwin::new(&project_json_with(vec![phase])).unwrap();
        assert_eq!(twin.advance_next(), AdvanceResult::Advanced);
        assert!(twin
            .twin
            .assembly_state
            .completed_activities
            .contains(&ActivityId(2)));
        assert_eq!(twin.advance_next(), AdvanceResult::Advanced);
        assert_eq!(twin.advance_next(), AdvanceResult::Complete);
    }

    /// Regression (phase 8, 8B17): "not ready" is distinct from "unsound"
    /// and from "complete" (was a bare `false`).
    #[test]
    fn advance_next_reports_not_ready_distinctly() {
        let mut p1 = tpt_yard_core::BuildPhase::new(PhaseId(1), "One", 4.0);
        p1.activities.push(
            AssemblyActivity::new(ActivityId(1), "needs 2", ActivityType::JoinBlock, 6.0)
                .with_dependencies(&[ActivityId(2)]),
        );
        let mut p2 = tpt_yard_core::BuildPhase::new(PhaseId(2), "Two", 4.0);
        p2.activities.push(AssemblyActivity::new(
            ActivityId(2),
            "phase two",
            ActivityType::JoinBlock,
            6.0,
        ));
        let Ok(mut twin) = WasmDigitalTwin::demo_from_json(&project_json_with(vec![p1, p2])) else {
            // The loader rejects the inverted cross-phase dependency; the
            // not-ready path is then unreachable from valid input.
            return;
        };
        assert_eq!(twin.advance_next(), AdvanceResult::NotReady);
        assert_eq!(twin.completed_count(), 0);
    }

    /// Regression (phase 8, 8B17): the weight/structural JSON was built
    /// with `format!` and printed `NaN`/`inf`, which is not JSON.
    #[test]
    fn reports_are_valid_json_for_non_finite_numbers() {
        let mut twin = WasmDigitalTwin::new(&sample_project_json()).unwrap();
        twin.twin.weight_model.items[0].weight_kg = f64::MAX;
        twin.twin.weight_model.items[1].weight_kg = f64::MAX;
        twin.twin.weight_model.items[0].cog = Vector3::new(f64::NAN, 0.0, 0.0);
        twin.twin.weight_model.design_weight_kg = f64::INFINITY;
        let w = twin.get_weight_report();
        let c = twin.structural_check();
        assert!(Value::parse(&w).is_ok(), "{w}");
        assert!(Value::parse(&c).is_ok(), "{c}");
        assert!(!w.contains("NaN") && !w.contains("inf"), "{w}");
    }

    /// Real data path: a twin saved by the engine restores with its real
    /// weight items (not the demo even split).
    #[test]
    fn from_twin_json_uses_real_weights() {
        let demo = WasmDigitalTwin::new(&sample_project_json()).unwrap();
        let mut real = demo.twin.clone();
        real.weight_model.items[0].weight_kg = 2_500.0;
        let doc = real.to_json().unwrap().to_string_compact();
        let mut twin = WasmDigitalTwin::real_from_json(&doc).unwrap();
        assert_eq!(twin.advance_next(), AdvanceResult::Advanced);
        let report = twin.get_weight_report();
        assert_eq!(report_num(&report, "installed_kg"), 2500.0, "{report}");
        assert!(WasmDigitalTwin::real_from_json("{ nope").is_err());
    }

    /// Regression (review 7A/A10): malformed input throws a catchable
    /// `JsError` instead of panicking inside the WASM boundary.
    /// (`JsError::new` only works on wasm targets, so the error path runs
    /// under the `wasm-pack test` job; native gets the source-level check.)
    #[cfg(target_arch = "wasm32")]
    #[test]
    fn malformed_input_is_a_js_error_not_a_panic() {
        let Err(err) = WasmDigitalTwin::new("{ not json }") else {
            panic!("malformed JSON must be rejected");
        };
        assert!(
            format!("{err:?}").contains("invalid project json"),
            "{err:?}"
        );
    }

    #[test]
    fn malformed_project_json_rejected_at_source() {
        assert!(VesselProject::from_json_str("{ not json }").is_err());
        assert!(WasmDigitalTwin::demo_from_json("{ not json }").is_err());
    }

    /// Input boundary (8B13): the bay count is bounded.
    #[test]
    fn orbital_bays_are_bounded() {
        assert!(WasmOrbitalAssembly::build(0).is_err());
        assert!(WasmOrbitalAssembly::build(MAX_BAYS + 1).is_err());
        assert!(WasmOrbitalAssembly::build(u32::MAX).is_err());
        assert!(WasmOrbitalAssembly::build(1).is_ok());
    }

    #[test]
    fn orbital_assembly_wasm_facade() {
        let mut asm = WasmOrbitalAssembly::new(3).unwrap();
        assert_eq!(asm.get_installed().len(), 0);
        // 18 steps: 3 bays x 6 actions.
        for _ in 0..18 {
            assert!(asm.simulate_next_step().unwrap());
        }
        assert!(!asm.simulate_next_step().unwrap()); // exhausted
        assert_eq!(asm.steps_done(), 18);
        assert_eq!(asm.get_installed().len(), 12); // 4 floats x 3 bays
        assert_eq!(asm.get_robot_pose().len(), 4);
    }
}
