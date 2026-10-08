//! Structural analysis of incomplete structures at every build phase.
//!
//! In-service analysis tools assume the vessel is complete. During
//! construction it is not: blocks are missing, welds are partial, and the
//! loads are entirely different — crane picks, temporary supports, launching
//! ways. This crate analyses the structure *as it exists at a phase*:
//!
//! - [`ConstructionStructuralSolver::analyze_at_phase`] — assembles a truss
//!   model from the elements erected so far and solves the phase load cases
//!   (see [`fem`] for the solver).
//! - [`ConstructionStructuralSolver::lifting_analysis`] — crane pick
//!   statics: sling loads from lift-point geometry, tip check against the
//!   CoG, utilization against sling and crane capacity.
//! - [`ConstructionStructuralSolver::launch_analysis`] — load-case screening
//!   for launch methods (way pressure, tipping). Detailed launch physics
//!   lives in `tpt-yard-launch` (Phase 3).
//!
//! The structural substrate (`tpt-fem`) is not yet published; this crate
//! vendors a small truss solver ([`fem::TrussModel`]) behind the same
//! concepts, so the swap is mechanical when the substrate lands.
//!
//! # Example
//!
//! ```
//! use tpt_yard_core::{PhaseId, Vector3};
//! use tpt_yard_structural::{
//!     ConstructionLoad, ConstructionStructuralSolver, PartialElement,
//!     PartialStructure, Support,
//! };
//!
//! // A two-member gallows frame; the diagonal is erected at phase 2.
//! let structure = PartialStructure {
//!     nodes: vec![
//!         Vector3::new(0.0, 0.0, 4.0), // 0: post top
//!         Vector3::new(0.0, 0.0, 0.0), // 1: post base
//!         Vector3::new(3.0, 0.0, 4.0), // 2: boom tip
//!     ],
//!     elements: vec![
//!         PartialElement { nodes: [1, 0], area_m2: 0.01,
//!             youngs_modulus_gpa: 210.0, density_kg_m3: 7850.0,
//!             erected_at: PhaseId(1) },
//!         PartialElement { nodes: [0, 2], area_m2: 0.005,
//!             youngs_modulus_gpa: 210.0, density_kg_m3: 0.0,
//!             erected_at: PhaseId(1) },
//!         PartialElement { nodes: [1, 2], area_m2: 0.004,
//!             youngs_modulus_gpa: 210.0, density_kg_m3: 0.0,
//!             erected_at: PhaseId(2) },
//!     ],
//!     supports: vec![
//!         Support { node: 1, fix_x: true, fix_y: true, fix_z: true },
//!         Support { node: 0, fix_x: true, fix_y: true, fix_z: false },
//!         Support { node: 2, fix_x: false, fix_y: true, fix_z: false },
//!     ],
//! };
//! let solver = ConstructionStructuralSolver::new(structure, 355.0);
//!
//! // At phase 1 the boom hangs as a mechanism on the post — flagged, not
//! // silently solved.
//! let r1 = solver.analyze_at_phase(PhaseId(1), &[ConstructionLoad::Gravity]);
//! assert!(r1.is_err() || !r1.unwrap().passed);
//! ```

use std::fmt;

use tpt_yard_core::{MassProperties, PhaseId, Vector3, VesselProject};

pub mod fem;
pub mod frame;
pub mod mindlin;
pub mod plates;
pub mod shell_fem;
pub mod shells;

pub use fem::{
    check_member_buckling, BucklingCheck, Element, EndFixity, FemError, MemberSection, NodalLoad,
    Node, Support, TrussModel, TrussSolution,
};
pub use frame::{
    FrameElement, FrameError, FrameLoad, FrameModel, FrameNode, FrameSolution, FrameSupport,
    MemberLoad,
};
pub use plates::{PlateElement, PlateError, PlateModel, PlateNode, PlateSolution, PlateSupport};
pub use shell_fem::{
    ShellElement, ShellError, ShellModel, ShellNodalLoad, ShellSolution, ShellSupport,
};

/// One structural member with the phase at which it enters the structure.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PartialElement {
    /// Node indices into [`PartialStructure::nodes`].
    pub nodes: [usize; 2],
    /// Cross-section area, m².
    pub area_m2: f64,
    /// Young's modulus, GPa.
    pub youngs_modulus_gpa: f64,
    /// Density, kg/m³ (self weight; 0 to ignore).
    pub density_kg_m3: f64,
    /// The phase at/after which this member is erected and load-bearing.
    pub erected_at: PhaseId,
}

/// The evolving structure: all members, each tagged with its erection phase.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct PartialStructure {
    /// Node positions, m.
    pub nodes: Vec<Vector3>,
    /// Members with erection phases.
    pub elements: Vec<PartialElement>,
    /// Supports (assumed present from phase 1 — foundations first).
    pub supports: Vec<Support>,
}

impl PartialStructure {
    /// Sub-model of everything erected at or before `phase`.
    ///
    /// # Errors
    ///
    /// [`FemError::NoActiveElements`] when nothing is erected yet.
    pub fn model_at_phase(&self, phase: PhaseId) -> Result<TrussModel, FemError> {
        let active: Vec<Element> = self
            .elements
            .iter()
            .filter(|e| e.erected_at <= phase)
            .map(|e| Element {
                nodes: e.nodes,
                area_m2: e.area_m2,
                youngs_modulus_gpa: e.youngs_modulus_gpa,
                density_kg_m3: e.density_kg_m3,
            })
            .collect();
        if active.is_empty() {
            return Err(FemError::NoActiveElements);
        }
        Ok(TrussModel {
            nodes: self.nodes.iter().map(|&p| Node { position: p }).collect(),
            elements: active,
            supports: self.supports.clone(),
            loads: Vec::new(),
        })
    }
}

/// Loads applied during construction (spec §5, Domain 2).
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ConstructionLoad {
    /// Self weight of everything erected at the phase. Element self weight
    /// is applied **only** when this load is present in the load set.
    Gravity,
    /// Wind pressure on the exposed structure.
    Wind {
        /// Mean wind speed, m/s.
        speed_ms: f64,
        /// Direction, degrees from +X (plan view).
        direction_deg: f64,
        /// Projected exposed area, m² (caller estimates from the geometry).
        exposed_area_m2: f64,
        /// Node that receives the resulting force.
        application_node: usize,
    },
    /// Wind with explicit aerodynamic factors: `F = q·Cd·Kz·A` with
    /// `q = 0.613 v²` Pa. [`ConstructionLoad::Wind`] is this with
    /// `drag_coefficient = 1.0` and `height_factor = 1.0`. The factors are
    /// inputs, not defaults from a code table: take them from the governing
    /// wind code for the site and structure shape.
    WindDrag {
        /// Mean wind speed, m/s.
        speed_ms: f64,
        /// Direction, degrees from +X (plan view).
        direction_deg: f64,
        /// Projected exposed area, m².
        exposed_area_m2: f64,
        /// Node that receives the resulting force.
        application_node: usize,
        /// Drag (shape) coefficient `Cd`, dimensionless, > 0.
        drag_coefficient: f64,
        /// Height/exposure factor `Kz`, dimensionless, > 0.
        height_factor: f64,
    },
    /// A crane load: the hook load applied at a node with a dynamic factor.
    CraneLoad {
        /// Hook load, kN.
        capacity_kn: f64,
        /// Dynamic amplification (1.0 static, 1.1–1.25 typical picks).
        dynamic_factor: f64,
        /// Loaded node.
        node: usize,
    },
    /// Hydrostatic pressure on a submerged area.
    Hydrostatic {
        /// Pressure, kPa.
        pressure_kpa: f64,
        /// Loaded area, m².
        area_m2: f64,
        /// Loaded node.
        node: usize,
    },
    /// Wave slamming impact force.
    WaveSlamming {
        /// Impact force, kN.
        force_kn: f64,
        /// Loaded node.
        node: usize,
    },
    /// Docking impulse.
    Docking {
        /// Force, kN.
        force_kn: f64,
        /// Loaded node.
        node: usize,
    },
    /// Robotic arm reaction.
    RoboticArm {
        /// Force, N.
        force_n: f64,
        /// Loaded node.
        node: usize,
    },
    /// Welding thermal load — resolved by the welding crate's distortion
    /// model, not the truss solver; kept in the enum so phase load sets are
    /// complete and auditable.
    WeldingThermal {
        /// Heat input, kJ/mm.
        heat_input_kj_mm: f64,
    },
}

/// Result of a phase structural analysis.
#[derive(Debug, Clone, PartialEq)]
pub struct StructuralResult {
    /// The phase analysed.
    pub phase: PhaseId,
    /// Number of members in the model.
    pub active_members: usize,
    /// Largest nodal displacement, mm.
    pub max_displacement_mm: f64,
    /// Largest absolute axial stress, MPa.
    pub max_axial_stress_mpa: f64,
    /// `max_axial_stress / allowable`.
    pub max_utilization: f64,
    /// All utilizations ≤ 1.
    pub passed: bool,
    /// Findings and any model notes.
    pub notes: Vec<String>,
}

/// A rigid body being lifted.
#[derive(Debug, Clone, PartialEq)]
pub struct LiftableBody {
    /// Mass properties (weight and CoG).
    pub mass_properties: MassProperties,
}

/// Result of a lifting analysis.
#[derive(Debug, Clone, PartialEq)]
pub struct LiftingResult {
    /// Tension per sling leg, kN (indexed like the lift points).
    pub sling_loads_kn: Vec<f64>,
    /// `max_leg_tension / sling_capacity`.
    pub max_leg_utilization: f64,
    /// Total hook load / crane capacity.
    pub crane_utilization: f64,
    /// Angle of each sling leg from the horizontal, degrees.
    pub sling_angles_deg: Vec<f64>,
    /// True if every check passes.
    pub safe: bool,
    /// Findings.
    pub notes: Vec<String>,
}

/// Simplified launch method for load-case screening.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum LaunchCase {
    /// End launch down sloping ways.
    Slipway {
        /// Way slope, degrees from horizontal.
        slope_deg: f64,
        /// Total way length in contact, m.
        way_length_m: f64,
        /// Total way width (all ways), m.
        way_width_m: f64,
    },
    /// Float-out from a building dock.
    DrydockFlooding,
    /// 90° side launch.
    SideLaunch,
    /// Shiplift / platform transfer.
    Shiplift,
}

/// Result of a launch load-case screening.
#[derive(Debug, Clone, PartialEq)]
pub struct LaunchResult {
    /// The launch case analysed.
    pub case: LaunchCase,
    /// Maximum way/ground pressure, MPa.
    pub max_pressure_mpa: f64,
    /// Longitudinal CoG margin along the ways, 0–1 (1 = centred). `None`
    /// means the screening does not model tipping (it needs the CoG
    /// position relative to the ways, which the screening input lacks):
    /// run the `tpt-yard-launch` simulation, do not read it as a pass.
    pub tipping_margin: Option<f64>,
    /// True if pressures and stability are within screening limits.
    pub within_limits: bool,
    /// Findings.
    pub notes: Vec<String>,
}

/// Errors of the construction solver.
#[derive(Debug, Clone, PartialEq)]
pub enum StructuralError {
    /// The FEM sub-solver failed.
    Fem(FemError),
    /// Lifting needs at least two lift points.
    TooFewLiftPoints,
    /// A lift point or node index is out of range.
    OutOfRange,
    /// The load case has no screening model here — run the detailed
    /// `tpt-yard-launch` analysis for it.
    NotScreenable,
    /// An input value is NaN, infinite or outside its physical range (for
    /// example a non-positive allowable stress).
    InvalidInput(&'static str),
}

impl fmt::Display for StructuralError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            StructuralError::Fem(e) => write!(f, "fem: {e}"),
            StructuralError::TooFewLiftPoints => {
                f.write_str("at least two lift points are required")
            }
            StructuralError::OutOfRange => f.write_str("index out of range"),
            StructuralError::InvalidInput(what) => write!(f, "invalid input: {what}"),
            StructuralError::NotScreenable => {
                f.write_str("not screenable here: use the detailed tpt-yard-launch analysis")
            }
        }
    }
}

impl std::error::Error for StructuralError {}

impl From<FemError> for StructuralError {
    fn from(e: FemError) -> Self {
        StructuralError::Fem(e)
    }
}

/// Analyzes incomplete structures at each build phase.
#[derive(Debug, Clone, PartialEq)]
pub struct ConstructionStructuralSolver {
    /// The evolving structure.
    pub structure: PartialStructure,
    /// Allowable axial stress, MPa (e.g. yield with safety factor applied).
    pub allowable_stress_mpa: f64,
    /// Allowable way/ground pressure for launch screening, MPa.
    pub allowable_ground_pressure_mpa: f64,
    /// Optional compression-member buckling data. When `None`, the phase
    /// check is stress-only and says so in the notes.
    pub buckling: Option<BucklingSpec>,
}

/// Section data for the compression-member buckling check of
/// [`ConstructionStructuralSolver::analyze_at_phase`] (the truss model
/// carries area only, so the radius of gyration must be supplied).
#[derive(Debug, Clone, PartialEq)]
pub struct BucklingSpec {
    /// Yield strength used for the stocky-member cap, MPa.
    pub yield_mpa: f64,
    /// Radius of gyration per element, m, indexed like
    /// [`PartialStructure::elements`].
    pub radii_of_gyration_m: Vec<f64>,
    /// End fixity applied to every member (pinned-pinned for a truss).
    pub end_fixity: EndFixity,
}

impl ConstructionStructuralSolver {
    /// Creates a solver with the classic 500 kPa launch-way screening limit.
    pub fn new(structure: PartialStructure, allowable_stress_mpa: f64) -> Self {
        Self {
            structure,
            allowable_stress_mpa,
            allowable_ground_pressure_mpa: 0.5,
            buckling: None,
        }
    }

    /// Enables the compression-member buckling check.
    pub fn with_buckling(mut self, spec: BucklingSpec) -> Self {
        self.buckling = Some(spec);
        self
    }

    /// Analyzes the structure as it stands at the end of `phase`, under the
    /// given construction loads.
    ///
    /// # Errors
    ///
    /// [`StructuralError`] if nothing is erected yet, the staging is a
    /// mechanism, or indices are out of range.
    pub fn analyze_at_phase(
        &self,
        phase: PhaseId,
        loads: &[ConstructionLoad],
    ) -> Result<StructuralResult, StructuralError> {
        if !finite_positive(self.allowable_stress_mpa) {
            return Err(StructuralError::InvalidInput(
                "allowable stress must be finite and positive",
            ));
        }
        for load in loads {
            let values: &[f64] = match load {
                ConstructionLoad::Gravity => &[],
                ConstructionLoad::Wind {
                    speed_ms,
                    direction_deg,
                    exposed_area_m2,
                    ..
                } => &[*speed_ms, *direction_deg, *exposed_area_m2],
                ConstructionLoad::WindDrag {
                    speed_ms,
                    direction_deg,
                    exposed_area_m2,
                    ..
                } => &[*speed_ms, *direction_deg, *exposed_area_m2],
                ConstructionLoad::CraneLoad {
                    capacity_kn,
                    dynamic_factor,
                    ..
                } => &[*capacity_kn, *dynamic_factor],
                ConstructionLoad::Hydrostatic {
                    pressure_kpa,
                    area_m2,
                    ..
                } => &[*pressure_kpa, *area_m2],
                ConstructionLoad::WaveSlamming { force_kn, .. }
                | ConstructionLoad::Docking { force_kn, .. } => &[*force_kn],
                ConstructionLoad::RoboticArm { force_n, .. } => &[*force_n],
                ConstructionLoad::WeldingThermal { heat_input_kj_mm } => &[*heat_input_kj_mm],
            };
            if values.iter().any(|v| !v.is_finite()) {
                return Err(StructuralError::InvalidInput("load values must be finite"));
            }
        }
        let mut model = self.structure.model_at_phase(phase)?;
        let mut notes = Vec::new();

        // Self weight is a load case like any other: without a Gravity
        // load in the set, the elements carry no weight.
        if !loads.iter().any(|l| matches!(l, ConstructionLoad::Gravity)) {
            for e in &mut model.elements {
                e.density_kg_m3 = 0.0;
            }
        }

        for load in loads {
            match *load {
                ConstructionLoad::Gravity => {} // element self weight is assembled by the model
                ConstructionLoad::Wind {
                    speed_ms,
                    direction_deg,
                    exposed_area_m2,
                    application_node,
                } => {
                    self.apply_wind(
                        &mut model,
                        &mut notes,
                        (speed_ms, direction_deg, exposed_area_m2, application_node),
                        (1.0, 1.0),
                    )?;
                }
                ConstructionLoad::WindDrag {
                    speed_ms,
                    direction_deg,
                    exposed_area_m2,
                    application_node,
                    drag_coefficient,
                    height_factor,
                } => {
                    if !finite_positive(drag_coefficient) || !finite_positive(height_factor) {
                        return Err(StructuralError::InvalidInput(
                            "wind drag coefficient and height factor must be finite and positive",
                        ));
                    }
                    self.apply_wind(
                        &mut model,
                        &mut notes,
                        (speed_ms, direction_deg, exposed_area_m2, application_node),
                        (drag_coefficient, height_factor),
                    )?;
                }
                ConstructionLoad::CraneLoad {
                    capacity_kn,
                    dynamic_factor,
                    node,
                } => {
                    if node >= self.structure.nodes.len() {
                        return Err(StructuralError::OutOfRange);
                    }
                    model.loads.push(NodalLoad {
                        node,
                        force: Vector3::new(0.0, 0.0, -capacity_kn * 1000.0 * dynamic_factor),
                    });
                    notes.push(format!(
                        "crane pick {:.0} kN ×{dynamic_factor} at node {node}",
                        capacity_kn
                    ));
                }
                ConstructionLoad::Hydrostatic {
                    pressure_kpa,
                    area_m2,
                    node,
                } => {
                    if node >= self.structure.nodes.len() {
                        return Err(StructuralError::OutOfRange);
                    }
                    let f = pressure_kpa * 1000.0 * area_m2;
                    model.loads.push(NodalLoad {
                        node,
                        force: Vector3::new(0.0, 0.0, f),
                    });
                    notes.push(format!("hydrostatic {f:.0} N at node {node}"));
                }
                ConstructionLoad::WaveSlamming { force_kn, node }
                | ConstructionLoad::Docking { force_kn, node } => {
                    if node >= self.structure.nodes.len() {
                        return Err(StructuralError::OutOfRange);
                    }
                    model.loads.push(NodalLoad {
                        node,
                        force: Vector3::new(-force_kn * 1000.0, 0.0, 0.0),
                    });
                    notes.push(format!("impact {force_kn:.0} kN at node {node}"));
                }
                ConstructionLoad::RoboticArm { force_n, node } => {
                    if node >= self.structure.nodes.len() {
                        return Err(StructuralError::OutOfRange);
                    }
                    model.loads.push(NodalLoad {
                        node,
                        force: Vector3::new(0.0, 0.0, -force_n),
                    });
                }
                ConstructionLoad::WeldingThermal { heat_input_kj_mm } => {
                    notes.push(format!(
                        "welding thermal {heat_input_kj_mm} kJ/mm: resolved by tpt-yard-welding, excluded from the truss model"
                    ));
                }
            }
        }

        let solution = model.solve()?;
        let max_stress = solution
            .axial_forces
            .iter()
            .zip(&model.elements)
            .map(|(n, e)| (n.abs() / e.area_m2) / 1e6) // MPa
            .fold(0.0f64, f64::max);
        let mut utilization = max_stress / self.allowable_stress_mpa;
        let mut passed = utilization < 1.0;
        if utilization >= 1.0 {
            notes.push(format!(
                "utilization {utilization:.2} exceeds 1.0 at this phase"
            ));
        }

        // Compression members can buckle long before the axial stress
        // reaches the allowable.
        let any_compression = solution.axial_forces.iter().any(|&n| n < 0.0);
        match &self.buckling {
            None => {
                if any_compression {
                    notes.push(
                        "compression members present but no buckling data supplied: stress-only check (set `buckling`)"
                            .into(),
                    );
                }
            }
            Some(spec) => {
                if !finite_positive(spec.yield_mpa) {
                    return Err(StructuralError::InvalidInput(
                        "buckling yield strength must be finite and positive",
                    ));
                }
                let active: Vec<usize> = self
                    .structure
                    .elements
                    .iter()
                    .enumerate()
                    .filter(|(_, e)| e.erected_at <= phase)
                    .map(|(i, _)| i)
                    .collect();
                for (k, &orig) in active.iter().enumerate() {
                    let force = solution.axial_forces[k];
                    if force >= 0.0 {
                        continue; // tension: no buckling
                    }
                    let el = &self.structure.elements[orig];
                    let r = spec.radii_of_gyration_m.get(orig).copied().ok_or(
                        StructuralError::InvalidInput("missing radius of gyration for a member"),
                    )?;
                    if !finite_positive(r) {
                        return Err(StructuralError::InvalidInput(
                            "radius of gyration must be finite and positive",
                        ));
                    }
                    let mut material = tpt_yard_core::Material::ah36();
                    material.youngs_modulus_gpa = el.youngs_modulus_gpa;
                    material.yield_mpa = spec.yield_mpa;
                    let length = self.structure.nodes[el.nodes[0]]
                        .distance(self.structure.nodes[el.nodes[1]]);
                    let check = check_member_buckling(
                        &MemberSection {
                            area_m2: el.area_m2,
                            radius_of_gyration_m: r,
                        },
                        &material,
                        length,
                        spec.end_fixity,
                        -force,
                    );
                    utilization = utilization.max(check.utilization);
                    if !check.passed {
                        passed = false;
                        for n in check.notes {
                            notes.push(format!("member {orig}: {n}"));
                        }
                    }
                }
            }
        }
        Ok(StructuralResult {
            phase,
            active_members: model.elements.len(),
            max_displacement_mm: solution.max_displacement_m * 1000.0,
            max_axial_stress_mpa: max_stress,
            max_utilization: utilization,
            passed,
            notes,
        })
    }

    /// Quasi-static wind drag `F = 0.613 v² · Cd · Kz · A` along the wind
    /// direction at one node.
    fn apply_wind(
        &self,
        model: &mut TrussModel,
        notes: &mut Vec<String>,
        (speed_ms, direction_deg, exposed_area_m2, node): (f64, f64, f64, usize),
        (cd, kz): (f64, f64),
    ) -> Result<(), StructuralError> {
        if node >= self.structure.nodes.len() {
            return Err(StructuralError::OutOfRange);
        }
        if !speed_ms.is_finite() || !direction_deg.is_finite() || !exposed_area_m2.is_finite() {
            return Err(StructuralError::InvalidInput(
                "wind speed, direction and area must be finite",
            ));
        }
        let p = 0.613 * speed_ms * speed_ms; // Pa
        let f = p * cd * kz * exposed_area_m2;
        let rad = direction_deg.to_radians();
        model.loads.push(NodalLoad {
            node,
            force: Vector3::new(f * rad.cos(), f * rad.sin(), 0.0),
        });
        notes.push(format!(
            "wind {speed_ms} m/s (Cd {cd}, Kz {kz}) → {f:.0} N applied at node {node}"
        ));
        Ok(())
    }

    /// Crane pick statics for a block (static: dynamic amplification factor
    /// 1.0). See [`ConstructionStructuralSolver::lifting_analysis_with`].
    ///
    /// # Errors
    ///
    /// [`StructuralError::TooFewLiftPoints`] under two points;
    /// [`StructuralError::OutOfRange`] on bad `body`/point input.
    pub fn lifting_analysis(
        &self,
        body: &LiftableBody,
        sling_capacity_kn: f64,
        crane_capacity_kn: f64,
        lift_points: &[Vector3],
        hook_height_above_lifts_m: f64,
    ) -> Result<LiftingResult, StructuralError> {
        self.lifting_analysis_with(
            body,
            sling_capacity_kn,
            crane_capacity_kn,
            lift_points,
            hook_height_above_lifts_m,
            1.0,
        )
    }

    /// Crane pick statics for a block with a dynamic amplification factor.
    ///
    /// The hook sits directly above the **CoG projection** (a statically
    /// correct pick); legs run from each lift point up to the hook at
    /// `hook_height_above_lifts_m`. The pick weight is `m·g·daf`; `daf` is a
    /// caller input (1.0 static; take the value from the governing lifting
    /// practice for the crane, sea state and rigging, it is not defaulted
    /// from a table here). Load shares come from [`sling_load_shares`]:
    /// the exact lever rule for 2 points and, for 3 or more, the
    /// non-negative minimum-norm distribution that satisfies force and
    /// moment equilibrium about the CoG. Leg tension = share / sin(angle
    /// from horizontal).
    ///
    /// Checks (any failure makes `safe = false`): CoG projection inside the
    /// lift-point **convex hull** (tip; for two points the CoG must lie on
    /// the segment, not merely in its bounding box), leg utilization, crane
    /// utilization (hook load + 5 % rigging against `crane_capacity_kn`),
    /// and the 30° minimum sling-angle practice guideline.
    ///
    /// # Errors
    ///
    /// [`StructuralError::TooFewLiftPoints`] under two points;
    /// [`StructuralError::OutOfRange`] on bad `body`/point input or a `daf`
    /// that is NaN, infinite or below 1.0.
    pub fn lifting_analysis_with(
        &self,
        body: &LiftableBody,
        sling_capacity_kn: f64,
        crane_capacity_kn: f64,
        lift_points: &[Vector3],
        hook_height_above_lifts_m: f64,
        daf: f64,
    ) -> Result<LiftingResult, StructuralError> {
        if lift_points.len() < 2 {
            return Err(StructuralError::TooFewLiftPoints);
        }
        if !finite_positive(body.mass_properties.mass_kg)
            || !finite_positive(sling_capacity_kn)
            || !finite_positive(crane_capacity_kn)
            || !finite_positive(hook_height_above_lifts_m)
            || !daf.is_finite()
            || daf < 1.0
        {
            return Err(StructuralError::OutOfRange);
        }
        let weight_n = body.mass_properties.mass_kg * 9.81 * daf;
        let cog = body.mass_properties.cog;
        let n = lift_points.len();

        // Statically correct pick: hook over the CoG projection.
        let hook_xy = Vector3::new(cog.x, cog.y, 0.0);

        // Tip check: the CoG projection must lie inside the convex hull of
        // the lift points (the AABB is a superset and would let corners
        // pass that would actually tip).
        let mut notes = Vec::new();
        let mut safe = true;
        if !cog_in_convex_hull(cog, lift_points) {
            safe = false;
            notes.push(
                "CoG projects outside the lift points: the block would tip on the pick".to_string(),
            );
        }
        if daf > 1.0 {
            notes.push(format!("dynamic amplification factor {daf} applied"));
        }

        let shares = sling_load_shares(cog, lift_points);

        let mut sling_loads_kn = Vec::with_capacity(n);
        let mut angles = Vec::with_capacity(n);
        let mut max_leg = 0.0f64;
        for (i, p) in lift_points.iter().enumerate() {
            let dx = (p.x - hook_xy.x).hypot(p.y - hook_xy.y);
            let theta = (hook_height_above_lifts_m.max(1e-6)).atan2(dx.max(1e-6));
            angles.push(theta.to_degrees());
            let leg_n = weight_n * shares[i] / theta.sin();
            let leg_kn = leg_n / 1000.0;
            max_leg = max_leg.max(leg_kn / sling_capacity_kn);
            sling_loads_kn.push(leg_kn);
        }
        if max_leg > 1.0 {
            safe = false;
            notes.push(format!("sling utilization {max_leg:.2} exceeds 1.0"));
        }
        // Crane utilization: hook load + a 5% rigging allowance.
        let hook_kn = weight_n / 1000.0 * 1.05;
        let crane_util = hook_kn / crane_capacity_kn;
        if crane_util > 1.0 {
            safe = false;
            notes.push(format!(
                "crane utilization {crane_util:.2} exceeds 1.0 (hook {hook_kn:.0} kN vs crane {crane_capacity_kn:.0} kN)"
            ));
        }
        for (i, a) in angles.iter().enumerate() {
            if *a < 30.0 {
                safe = false;
                notes.push(format!(
                    "sling {i} at {a:.0}° from horizontal: below the 30° practice guideline"
                ));
            }
        }

        Ok(LiftingResult {
            sling_loads_kn,
            max_leg_utilization: max_leg,
            crane_utilization: crane_util,
            sling_angles_deg: angles,
            safe,
            notes,
        })
    }

    /// Launch load-case screening (detailed physics in `tpt-yard-launch`).
    ///
    /// Slipway: normal way pressure `P = W·cos(slope)/(L_way · b_way)`
    /// against the screening limit, with the CoG-centred resting tipping
    /// assumption stated in the notes. Other launch cases have no
    /// screening model here — they return
    /// [`StructuralError::NotScreenable`] rather than a made-up pass.
    ///
    /// # Errors
    ///
    /// [`StructuralError::OutOfRange`] for degenerate way geometry,
    /// [`StructuralError::NotScreenable`] for cases this screening pass
    /// does not model.
    pub fn launch_analysis(
        &self,
        vessel: &VesselProject,
        weight: &MassProperties,
        case: LaunchCase,
    ) -> Result<LaunchResult, StructuralError> {
        let mut notes = Vec::new();
        match case {
            LaunchCase::Slipway {
                slope_deg,
                way_length_m,
                way_width_m,
            } => {
                if !finite_positive(way_length_m)
                    || !finite_positive(way_width_m)
                    || !finite_positive(weight.mass_kg)
                    || !slope_deg.is_finite()
                {
                    return Err(StructuralError::OutOfRange);
                }
                let weight_kn = weight.mass_kg * 9.81 / 1000.0;
                // Only the normal component loads the ways.
                let slope_rad = slope_deg.to_radians();
                let normal_kn = weight_kn * slope_rad.cos();
                let pressure_kpa = normal_kn / (way_length_m * way_width_m);
                let pressure_mpa = pressure_kpa / 1000.0;
                notes.push(format!(
                    "'{}' on ways at {slope_deg:.1}°: {normal_kn:.0} kN normal over {:.0} m² → {pressure_kpa:.0} kPa",
                    vessel.name,
                    way_length_m * way_width_m
                ));
                notes.push(
                    "screening assumes the CoG centred at rest; end-of-ways tipping needs the launch simulation".into(),
                );
                let within = pressure_mpa <= self.allowable_ground_pressure_mpa;
                Ok(LaunchResult {
                    case,
                    max_pressure_mpa: pressure_mpa,
                    tipping_margin: None, // not screened here
                    within_limits: within,
                    notes,
                })
            }
            LaunchCase::DrydockFlooding | LaunchCase::SideLaunch | LaunchCase::Shiplift => {
                Err(StructuralError::NotScreenable)
            }
        }
    }
}

/// True when the XY point lies on the segment `a`-`b` (within a tolerance
/// of 1e-6 of the span, plus 1e-9 m).
fn cog_near_segment(cog: Vector3, a: (f64, f64), b: (f64, f64)) -> bool {
    let (dx, dy) = (b.0 - a.0, b.1 - a.1);
    let len_sq = dx * dx + dy * dy;
    let t = if len_sq > 0.0 {
        (((cog.x - a.0) * dx + (cog.y - a.1) * dy) / len_sq).clamp(0.0, 1.0)
    } else {
        0.0
    };
    let dist = (cog.x - (a.0 + t * dx)).hypot(cog.y - (a.1 + t * dy));
    dist <= 1e-9 + 1e-6 * len_sq.sqrt()
}

/// Sling load shares (fractions of the pick weight, summing to 1) for a
/// hook over the CoG projection.
///
/// - 1 point: the whole load.
/// - 2 points: the exact lever rule (scalar projection of the CoG onto the
///   lift line, clamped to the segment).
/// - 3 or more: statically indeterminate (any non-negative shares that
///   balance force and moment are admissible), so the **non-negative
///   minimum-norm** solution of
///   `Σ sᵢ = 1`, `Σ sᵢ (pᵢ − cog) = 0` (planar), `sᵢ ≥ 0`
///   is taken: the smoothest distribution, which minimises `Σ sᵢ²` and
///   hence the peak share for a given pick. It is found exactly by
///   enumerating supports (n ≤ 12) and keeping the feasible equality
///   solution of least norm. When the CoG lies outside the lift hull no
///   non-negative equilibrium exists (the pick tips and fails the tip
///   check); the shares then fall back to the clamped, renormalised
///   unconstrained minimum-norm solution, for reporting only.
pub fn sling_load_shares(cog: Vector3, lift_points: &[Vector3]) -> Vec<f64> {
    let pts: Vec<(f64, f64)> = lift_points.iter().map(|p| (p.x, p.y)).collect();
    statics_shares(&pts, (cog.x, cog.y))
}

#[allow(clippy::needless_range_loop)] // 3x3 Gauss-Jordan reads clearer indexed
fn statics_shares(pts: &[(f64, f64)], cog: (f64, f64)) -> Vec<f64> {
    let n = pts.len();
    if n == 0 {
        return Vec::new();
    }
    if n == 1 {
        return vec![1.0];
    }
    if n == 2 {
        let (dx, dy) = (pts[1].0 - pts[0].0, pts[1].1 - pts[0].1);
        let len_sq = dx * dx + dy * dy;
        if len_sq <= 1e-9 {
            return vec![0.5, 0.5];
        }
        let t = (((cog.0 - pts[0].0) * dx + (cog.1 - pts[0].1) * dy) / len_sq).clamp(0.0, 1.0);
        return vec![1.0 - t, t];
    }
    let scale = pts
        .iter()
        .map(|p| (p.0 - cog.0).hypot(p.1 - cog.1))
        .fold(0.0_f64, f64::max);
    if !scale.is_finite() || scale < 1e-12 {
        return vec![1.0 / n as f64; n];
    }
    // Rows a_i = [1, dx/scale, dy/scale]; equilibrium is A s = [1, 0, 0].
    let a: Vec<[f64; 3]> = pts
        .iter()
        .map(|p| [1.0, (p.0 - cog.0) / scale, (p.1 - cog.1) / scale])
        .collect();
    let b = [1.0, 0.0, 0.0];

    // Minimum-norm solution on a support: s = A_S^T lambda, G lambda = b,
    // G = A_S A_S^T (3x3, possibly rank deficient but consistent).
    let solve_support = |mask: u32| -> Option<Vec<f64>> {
        let mut g = [[0.0_f64; 4]; 3];
        for (i, ai) in a.iter().enumerate() {
            if mask >> i & 1 == 1 {
                for r in 0..3 {
                    for c in 0..3 {
                        g[r][c] += ai[r] * ai[c];
                    }
                }
            }
        }
        for r in 0..3 {
            g[r][3] = b[r];
        }
        let tol = 1e-10 * (g[0][0] + g[1][1] + g[2][2]).max(1e-300);
        let mut lambda = [0.0_f64; 3];
        let mut pivot_col = [usize::MAX; 3];
        let mut row = 0;
        for col in 0..3 {
            if row == 3 {
                break;
            }
            let (mut best, mut best_v) = (row, g[row][col].abs());
            for r in row + 1..3 {
                if g[r][col].abs() > best_v {
                    best = r;
                    best_v = g[r][col].abs();
                }
            }
            if best_v <= tol {
                continue;
            }
            g.swap(row, best);
            for r in 0..3 {
                if r != row {
                    let f = g[r][col] / g[row][col];
                    for c in col..4 {
                        g[r][c] -= f * g[row][c];
                    }
                }
            }
            pivot_col[row] = col;
            row += 1;
        }
        // Rows without a pivot must be consistent (0 = 0).
        for r in row..3 {
            if g[r][3].abs() > 1e-9 {
                return None;
            }
        }
        for r in 0..row {
            let col = pivot_col[r];
            lambda[col] = g[r][3] / g[r][col];
        }
        let s: Vec<f64> = a
            .iter()
            .enumerate()
            .map(|(i, ai)| {
                if mask >> i & 1 == 1 {
                    ai[0] * lambda[0] + ai[1] * lambda[1] + ai[2] * lambda[2]
                } else {
                    0.0
                }
            })
            .collect();
        // Verify equilibrium (guards a numerically bad pivot).
        let resid = (0..3)
            .map(|r| {
                let v: f64 = s.iter().zip(&a).map(|(si, ai)| si * ai[r]).sum();
                (v - b[r]).abs()
            })
            .fold(0.0_f64, f64::max);
        (resid < 1e-9).then_some(s)
    };

    if n <= 12 {
        let mut best: Option<(f64, Vec<f64>)> = None;
        for mask in 1u32..(1u32 << n) {
            if let Some(s) = solve_support(mask) {
                if s.iter().all(|&v| v >= -1e-12) {
                    let norm: f64 = s.iter().map(|v| v * v).sum();
                    if best.as_ref().is_none_or(|(bn, _)| norm < *bn - 1e-15) {
                        best = Some((norm, s));
                    }
                }
            }
        }
        if let Some((_, s)) = best {
            return s.into_iter().map(|v| v.max(0.0)).collect();
        }
    }
    // No non-negative equilibrium (CoG outside the lift hull, or too many
    // points to enumerate): clamped, renormalised minimum-norm shares.
    let all = (1u32 << n.min(31)) - 1;
    let raw = if n <= 31 { solve_support(all) } else { None };
    match raw {
        Some(s) => {
            let c: Vec<f64> = s.iter().map(|v| v.max(0.0)).collect();
            let t: f64 = c.iter().sum();
            if t > 0.0 {
                c.iter().map(|v| v / t).collect()
            } else {
                vec![1.0 / n as f64; n]
            }
        }
        None => vec![1.0 / n as f64; n],
    }
}

/// True when `x` is finite and strictly positive (rejects NaN, which every
/// `x <= 0.0` guard lets through).
pub(crate) fn finite_positive(x: f64) -> bool {
    x.is_finite() && x > 0.0
}

/// True when the CoG's XY projection lies inside the convex hull of the
/// lift points (the pick-tipping test). Andrew's monotone chain hull, then
/// a ray-crossing point test; a degenerate (one or two distinct, or all
/// collinear) point set tests the distance from the CoG to the segment
/// between the extreme points (NOT the bounding box, which passes a
/// diagonal pick whose CoG is off the line).
fn cog_in_convex_hull(cog: Vector3, points: &[Vector3]) -> bool {
    if points.is_empty() {
        return false;
    }
    // Monotone chain on (x, y); duplicates collapse naturally.
    let mut pts: Vec<(f64, f64)> = points.iter().map(|p| (p.x, p.y)).collect();
    pts.sort_by(|a, b| a.0.total_cmp(&b.0).then(a.1.total_cmp(&b.1)));
    pts.dedup();
    if pts.len() < 3 {
        return cog_near_segment(cog, pts[0], pts[pts.len() - 1]);
    }
    let cross = |o: (f64, f64), a: (f64, f64), b: (f64, f64)| {
        (a.0 - o.0) * (b.1 - o.1) - (a.1 - o.1) * (b.0 - o.0)
    };
    let mut lower: Vec<(f64, f64)> = Vec::new();
    for &p in &pts {
        while lower.len() >= 2 && cross(lower[lower.len() - 2], lower[lower.len() - 1], p) <= 0.0 {
            lower.pop();
        }
        lower.push(p);
    }
    let mut upper: Vec<(f64, f64)> = Vec::new();
    for &p in pts.iter().rev() {
        while upper.len() >= 2 && cross(upper[upper.len() - 2], upper[upper.len() - 1], p) <= 0.0 {
            upper.pop();
        }
        upper.push(p);
    }
    lower.pop();
    upper.pop();
    let hull: Vec<(f64, f64)> = lower.into_iter().chain(upper).collect();
    if hull.len() < 3 {
        // All lifts collinear: the tip region is the extreme-points segment.
        return cog_near_segment(cog, pts[0], pts[pts.len() - 1]);
    }
    // Ray-crossing point-in-polygon (the guard condition guarantees
    // yi != yj, so the division is safe).
    let (px, py) = (cog.x, cog.y);
    let mut inside = false;
    let mut j = hull.len() - 1;
    for i in 0..hull.len() {
        let (xi, yi) = hull[i];
        let (xj, yj) = hull[j];
        if ((yi > py) != (yj > py)) && px < (xj - xi) * (py - yi) / (yj - yi) + xi {
            inside = !inside;
        }
        j = i;
    }
    inside
}

/// Strict JSON loading for `PartialStructure` (review 7C loader standards:
/// missing fields are `MissingField`, wrong types are `TypeError`, nothing
/// silently defaults; unknown *keys* are tolerated for forward
/// compatibility, but every value that enters the model is validated).
///
/// Wire format:
///
/// ```json
/// {
///   "nodes": [[0,0,0], [4,0,0]],
///   "elements": [{"nodes":[0,1], "area_m2":0.01, "youngs_modulus_gpa":210,
///                 "density_kg_m3":7850, "erected_at_phase":1}],
///   "supports": [{"node":0, "fix_x":true, "fix_y":true, "fix_z":true}],
///   "loads": {"gravity": true,
///             "wind": {"speed_ms":20, "direction_deg":90,
///                      "exposed_area_m2":15, "node":1},
///             "crane": {"capacity_kn":800, "dynamic_factor":1.15, "node":1}}
/// }
/// ```
///
/// `loads` is optional; `gravity` defaults to **true** there (a
/// construction-stage analysis without self weight is unusual enough to
/// warrant the explicit flag, not a silent one).
/// A partial structure plus its construction loads, as loaded from JSON.
#[derive(Debug, Clone, PartialEq)]
pub struct StructureWithLoads {
    /// The staged structure.
    pub structure: crate::PartialStructure,
    /// The construction loads for the analyses.
    pub loads: Vec<crate::ConstructionLoad>,
}

impl crate::PartialStructure {
    /// Deserializes from a JSON value produced by the wire format above.
    ///
    /// # Errors
    ///
    /// [`tpt_yard_core::CoreError`] on malformed payloads; node/element index
    /// consistency is re-checked by [`crate::ConstructionStructuralSolver`].
    pub fn from_json_with_loads(
        v: &tpt_yard_core::json::Value,
    ) -> Result<StructureWithLoads, tpt_yard_core::CoreError> {
        use tpt_yard_core::CoreError;
        let err = |msg: String| CoreError::type_error(msg);

        let field = |k: &str| {
            v.get(k)
                .ok_or_else(|| CoreError::missing_field(format!("structure.{k}")))
        };

        let mut nodes = Vec::new();
        let nodes_v = field("nodes")?;
        let nodes_arr = nodes_v
            .as_array()
            .ok_or_else(|| err("structure.nodes must be an array".into()))?;
        for (i, nv) in nodes_arr.iter().enumerate() {
            let a = nv
                .as_array()
                .ok_or_else(|| err(format!("structure.nodes[{i}] must be [x,y,z]")))?;
            if a.len() != 3 {
                return Err(err(format!("structure.nodes[{i}] must have 3 components")));
            }
            let mut p = [0.0_f64; 3];
            for (axis, comp) in a.iter().enumerate() {
                p[axis] = comp
                    .as_f64()
                    .ok_or_else(|| err(format!("structure.nodes[{i}][{axis}] must be a number")))?;
            }
            nodes.push(tpt_yard_core::Vector3::new(p[0], p[1], p[2]));
        }

        let mut elements = Vec::new();
        let elems_v = field("elements")?;
        let elems_arr = elems_v
            .as_array()
            .ok_or_else(|| err("structure.elements must be an array".into()))?;
        for (i, ev) in elems_arr.iter().enumerate() {
            let bad = |msg: String| err(format!("structure.elements[{i}]: {msg}"));
            let pair = ev
                .get("nodes")
                .ok_or_else(|| bad("missing 'nodes'".into()))?
                .as_array()
                .ok_or_else(|| bad("'nodes' must be an array".into()))?;
            if pair.len() != 2 {
                return Err(bad("'nodes' must have 2 entries".into()));
            }
            let n0 = pair[0]
                .as_u64()
                .ok_or_else(|| bad("'nodes[0]' must be a non-negative integer".into()))?;
            let n1 = pair[1]
                .as_u64()
                .ok_or_else(|| bad("'nodes[1]' must be a non-negative integer".into()))?;
            if n0 >= nodes.len() as u64 || n1 >= nodes.len() as u64 {
                return Err(bad(format!(
                    "node index ({n0},{n1}) outside the {} loaded nodes",
                    nodes.len()
                )));
            }
            let num = |k: &str| -> Result<f64, CoreError> {
                ev.get(k)
                    .ok_or_else(|| {
                        CoreError::missing_field(format!("structure.elements[{i}].{k}"))
                    })?
                    .as_f64()
                    .ok_or_else(|| bad(format!("'{k}' must be a number")))
            };
            let area = num("area_m2")?;
            let e_gpa = num("youngs_modulus_gpa")?;
            let density = num("density_kg_m3")?;
            if !area.is_finite() || area <= 0.0 {
                return Err(bad("'area_m2' must be finite and positive".into()));
            }
            if !e_gpa.is_finite() || e_gpa <= 0.0 {
                return Err(bad(
                    "'youngs_modulus_gpa' must be finite and positive".into()
                ));
            }
            if !density.is_finite() || density < 0.0 {
                return Err(bad("'density_kg_m3' must be finite and non-negative".into()));
            }
            let phase_v = ev.get("erected_at_phase").ok_or_else(|| {
                CoreError::missing_field(format!("structure.elements[{i}].erected_at_phase"))
            })?;
            let phase = phase_v
                .as_u64()
                .ok_or_else(|| bad("'erected_at_phase' must be a non-negative integer".into()))?;
            elements.push(crate::PartialElement {
                nodes: [n0 as usize, n1 as usize],
                area_m2: area,
                youngs_modulus_gpa: e_gpa,
                density_kg_m3: density,
                erected_at: tpt_yard_core::PhaseId(phase),
            });
        }

        let mut supports = Vec::new();
        if let Some(sup_v) = v.get("supports") {
            let sup_arr = sup_v
                .as_array()
                .ok_or_else(|| err("structure.supports must be an array".into()))?;
            for (i, sv) in sup_arr.iter().enumerate() {
                let bad = |msg: String| err(format!("structure.supports[{i}]: {msg}"));
                let node = sv
                    .get("node")
                    .ok_or_else(|| bad("missing 'node'".into()))?
                    .as_u64()
                    .ok_or_else(|| bad("'node' must be a non-negative integer".into()))?;
                if node >= nodes.len() as u64 {
                    return Err(bad(format!(
                        "node {node} outside the {} loaded nodes",
                        nodes.len()
                    )));
                }
                let flag = |k: &str| -> Result<bool, CoreError> {
                    sv.get(k)
                        .ok_or_else(|| {
                            CoreError::missing_field(format!("structure.supports[{i}].{k}"))
                        })?
                        .as_bool()
                        .ok_or_else(|| bad(format!("'{k}' must be a boolean")))
                };
                supports.push(crate::Support {
                    node: node as usize,
                    fix_x: flag("fix_x")?,
                    fix_y: flag("fix_y")?,
                    fix_z: flag("fix_z")?,
                });
            }
        }

        // Optional load specification.
        let mut loads: Vec<crate::ConstructionLoad> = Vec::new();
        if let Some(loads_v) = v.get("loads") {
            let gravity = loads_v
                .get("gravity")
                .map(|g| {
                    g.as_bool()
                        .ok_or_else(|| err("structure.loads.gravity must be a boolean".into()))
                })
                .transpose()?;
            if gravity.unwrap_or(true) {
                loads.push(crate::ConstructionLoad::Gravity);
            }
            if let Some(wind) = loads_v.get("wind") {
                let num = |k: &str| -> Result<f64, CoreError> {
                    wind.get(k)
                        .ok_or_else(|| {
                            CoreError::missing_field(format!("structure.loads.wind.{k}"))
                        })?
                        .as_f64()
                        .ok_or_else(|| err(format!("structure.loads.wind.{k} must be a number")))
                };
                let node = wind
                    .get("node")
                    .ok_or_else(|| CoreError::missing_field("structure.loads.wind.node"))?
                    .as_u64()
                    .ok_or_else(|| {
                        err("structure.loads.wind.node must be a non-negative integer".into())
                    })?;
                if node >= nodes.len() as u64 {
                    return Err(err(format!(
                        "structure.loads.wind.node {node} outside the loaded nodes"
                    )));
                }
                loads.push(crate::ConstructionLoad::Wind {
                    speed_ms: num("speed_ms")?,
                    direction_deg: num("direction_deg")?,
                    exposed_area_m2: num("exposed_area_m2")?,
                    application_node: node as usize,
                });
            }
            if let Some(crane) = loads_v.get("crane") {
                let num = |k: &str| -> Result<f64, CoreError> {
                    crane
                        .get(k)
                        .ok_or_else(|| {
                            CoreError::missing_field(format!("structure.loads.crane.{k}"))
                        })?
                        .as_f64()
                        .ok_or_else(|| err(format!("structure.loads.crane.{k} must be a number")))
                };
                let node = crane
                    .get("node")
                    .ok_or_else(|| CoreError::missing_field("structure.loads.crane.node"))?
                    .as_u64()
                    .ok_or_else(|| {
                        err("structure.loads.crane.node must be a non-negative integer".into())
                    })?;
                if node >= nodes.len() as u64 {
                    return Err(err(format!(
                        "structure.loads.crane.node {node} outside the loaded nodes"
                    )));
                }
                loads.push(crate::ConstructionLoad::CraneLoad {
                    capacity_kn: num("capacity_kn")?,
                    dynamic_factor: num("dynamic_factor")?,
                    node: node as usize,
                });
            }
        } else {
            loads.push(crate::ConstructionLoad::Gravity);
        }

        Ok(StructureWithLoads {
            structure: crate::PartialStructure {
                nodes,
                elements,
                supports,
            },
            loads,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tpt_yard_core::ConstructionMethod;

    fn gallows() -> PartialStructure {
        PartialStructure {
            nodes: vec![
                Vector3::new(0.0, 0.0, 4.0), // 0 post top
                Vector3::new(0.0, 0.0, 0.0), // 1 post base
                Vector3::new(3.0, 0.0, 4.0), // 2 boom tip
            ],
            elements: vec![
                PartialElement {
                    nodes: [1, 0],
                    area_m2: 0.01,
                    youngs_modulus_gpa: 210.0,
                    density_kg_m3: 7850.0,
                    erected_at: PhaseId(1),
                },
                PartialElement {
                    nodes: [0, 2],
                    area_m2: 0.005,
                    youngs_modulus_gpa: 210.0,
                    density_kg_m3: 0.0,
                    erected_at: PhaseId(1),
                },
                PartialElement {
                    nodes: [1, 2],
                    area_m2: 0.004,
                    youngs_modulus_gpa: 210.0,
                    density_kg_m3: 0.0,
                    erected_at: PhaseId(2),
                },
            ],
            // Erection-fixture restraints: the base is pinned; the post top
            // and boom tip are held laterally by temporary guy/roller
            // restraints (a planar triangle on one pin is a rigid-body
            // mechanism in 3D truss-land).
            supports: vec![
                Support::pinned(1),
                Support {
                    node: 0,
                    fix_x: true,
                    fix_y: true,
                    fix_z: false,
                },
                Support {
                    node: 2,
                    fix_x: false,
                    fix_y: true,
                    fix_z: false,
                },
            ],
        }
    }

    /// Verification: partial-structure analysis reflects erection staging.
    #[test]
    fn staged_structure_changes_load_path() {
        let solver = ConstructionStructuralSolver::new(gallows(), 355.0);

        // Phase 1: post + boom = a mechanism (boom tip can swing) — the
        // solver must refuse rather than return nonsense.
        let r1 = solver.analyze_at_phase(PhaseId(1), &[ConstructionLoad::Gravity]);
        assert!(matches!(
            r1,
            Err(StructuralError::Fem(FemError::SingularSystem))
        ));

        // Phase 2: diagonal closes the triangle — solvable, members = 3.
        let r2 = solver
            .analyze_at_phase(PhaseId(2), &[ConstructionLoad::Gravity])
            .expect("closed triangle must solve");
        assert_eq!(r2.active_members, 3);
        assert!(r2.max_axial_stress_mpa > 0.0);
        assert!(r2.passed, "self weight of 4 m post is far below 355 MPa");
    }

    #[test]
    fn crane_load_overstresses_when_allowable_is_tight() {
        let mut structure = gallows();
        // Steel already erected; drop the self weight to isolate the pick.
        for e in &mut structure.elements {
            e.density_kg_m3 = 0.0;
        }
        let solver = ConstructionStructuralSolver::new(structure, 100.0);
        let r = solver
            .analyze_at_phase(
                PhaseId(2),
                &[ConstructionLoad::CraneLoad {
                    capacity_kn: 500.0,
                    dynamic_factor: 1.25,
                    node: 2,
                }],
            )
            .unwrap();
        // Diagonal (A = 0.004 m²) carries a large share of 625 kN.
        assert!(r.max_axial_stress_mpa > 50.0);
        assert!(
            !r.passed,
            "625 kN on a 40 cm² diagonal is over 100 MPa allowable"
        );
        assert!(r.max_utilization > 1.0);
    }

    #[test]
    fn wind_load_is_directional() {
        let solver = ConstructionStructuralSolver::new(gallows(), 355.0);
        let r = solver
            .analyze_at_phase(
                PhaseId(2),
                &[ConstructionLoad::Wind {
                    speed_ms: 20.0,
                    direction_deg: 0.0,
                    exposed_area_m2: 10.0,
                    application_node: 2,
                }],
            )
            .unwrap();
        assert!(r.max_axial_stress_mpa > 0.0);
        assert_eq!(r.notes.iter().filter(|n| n.contains("wind")).count(), 1);
    }

    /// Verification: lifting a symmetric block loads both slings equally;
    /// an offset CoG shifts load to the nearer point.
    #[test]
    fn lifting_sling_loads_follow_lever_rule() {
        let solver = ConstructionStructuralSolver::new(PartialStructure::default(), 355.0);

        // 100 t block, 10 m wide, CoG centred, lifts at the ends.
        let body = LiftableBody {
            mass_properties: MassProperties {
                mass_kg: 100_000.0,
                cog: Vector3::new(5.0, 0.0, 0.0),
            },
        };
        let lifts = [Vector3::new(0.0, 0.0, 0.0), Vector3::new(10.0, 0.0, 0.0)];
        let r = solver
            .lifting_analysis(&body, 1000.0, 2000.0, &lifts, 4.0)
            .unwrap();
        assert!(r.safe);
        let w_kn = 100_000.0 * 9.81 / 1000.0;
        // Legs at atan(4/5) from horizontal.
        let expected = w_kn / 2.0 / 4.0f64.atan2(5.0).sin();
        assert!(
            (r.sling_loads_kn[0] - expected).abs() < 1.0,
            "{} vs {expected}",
            r.sling_loads_kn[0]
        );
        assert!((r.sling_loads_kn[1] - expected).abs() < 1.0);
        // Crane utilization against the crane capacity parameter.
        let hook_kn = w_kn * 1.05;
        assert!((r.crane_utilization - hook_kn / 2000.0).abs() < 1e-9);

        // Offset CoG: nearer point takes more (lever rule, 80/20).
        let offset = LiftableBody {
            mass_properties: MassProperties {
                mass_kg: 100_000.0,
                cog: Vector3::new(8.0, 0.0, 0.0),
            },
        };
        let r2 = solver
            .lifting_analysis(&offset, 1000.0, 2000.0, &lifts, 4.0)
            .unwrap();
        assert!(r2.sling_loads_kn[1] > r2.sling_loads_kn[0]);
        // Vertical components of the leg tensions are the 20/80 shares
        // (tension differs per leg because the angles differ when the hook
        // rides over the CoG).
        let th0 = 4.0f64.atan2(8.0).sin();
        let th1 = 4.0f64.atan2(2.0).sin();
        assert!(
            (r2.sling_loads_kn[0] * th0 / (r2.sling_loads_kn[1] * th1) - 0.25).abs() < 1e-9,
            "vertical shares must be 20/80"
        );
    }

    /// Regression (review 7A/A9): crane overload, shallow slings and an
    /// out-of-hull CoG must all fail the pick, and the tip check must use
    /// the convex hull (an AABB would pass a CoG outside the hull corner).
    #[test]
    fn lifting_failures_fail_safe() {
        let solver = ConstructionStructuralSolver::new(PartialStructure::default(), 355.0);
        let lifts = [Vector3::new(0.0, 0.0, 0.0), Vector3::new(10.0, 0.0, 0.0)];
        let body = LiftableBody {
            mass_properties: MassProperties {
                mass_kg: 100_000.0,
                cog: Vector3::new(5.0, 0.0, 0.0),
            },
        };

        // Crane overload: 500 t hook on a 300 t crane.
        let heavy = LiftableBody {
            mass_properties: MassProperties {
                mass_kg: 500_000.0,
                cog: Vector3::new(5.0, 0.0, 0.0),
            },
        };
        let r = solver
            .lifting_analysis(&heavy, 5000.0, 3000.0, &lifts, 4.0)
            .unwrap();
        assert!(!r.safe, "crane overload must fail the pick");
        assert!(r.crane_utilization > 1.0);
        assert!(r.notes.iter().any(|n| n.contains("crane utilization")));

        // Shallow slings: 1 m hook height on a 10 m span → ~11°.
        let r = solver
            .lifting_analysis(&body, 1000.0, 2000.0, &lifts, 1.0)
            .unwrap();
        assert!(!r.safe, "below-guideline sling angles must fail the pick");
        assert!(r.notes.iter().any(|n| n.contains("30°")));

        // Convex hull, not AABB: an L of lifts (three points) leaves a notch
        // that the AABB covers but the hull does not; a CoG in the notch tips.
        let l_lifts = [
            Vector3::new(0.0, 0.0, 0.0),
            Vector3::new(10.0, 0.0, 0.0),
            Vector3::new(0.0, 10.0, 0.0),
        ];
        // (9, 9) is inside the AABB [0,10]² but outside the triangle hull.
        let notch = LiftableBody {
            mass_properties: MassProperties {
                mass_kg: 10_000.0,
                cog: Vector3::new(9.0, 9.0, 0.0),
            },
        };
        let r = solver
            .lifting_analysis(&notch, 1000.0, 2000.0, &l_lifts, 8.0)
            .unwrap();
        assert!(!r.safe, "CoG outside the convex hull must tip the pick");
        assert!(r.notes.iter().any(|n| n.contains("tip")));

        // And a CoG inside the triangle passes the tip check.
        let inside = LiftableBody {
            mass_properties: MassProperties {
                mass_kg: 10_000.0,
                cog: Vector3::new(2.0, 2.0, 0.0),
            },
        };
        let r = solver
            .lifting_analysis(&inside, 1000.0, 2000.0, &l_lifts, 8.0)
            .unwrap();
        assert!(!r.notes.iter().any(|n| n.contains("tip")));
    }

    #[test]
    fn lifting_detects_tipping_and_slack_angles() {
        let solver = ConstructionStructuralSolver::new(PartialStructure::default(), 355.0);
        // CoG beyond the lift points → tip.
        let body = LiftableBody {
            mass_properties: MassProperties {
                mass_kg: 50_000.0,
                cog: Vector3::new(20.0, 0.0, 0.0),
            },
        };
        let lifts = [Vector3::new(0.0, 0.0, 0.0), Vector3::new(10.0, 0.0, 0.0)];
        let r = solver
            .lifting_analysis(&body, 1000.0, 2000.0, &lifts, 8.0)
            .unwrap();
        assert!(!r.safe);
        assert!(r.notes.iter().any(|n| n.contains("tip")));

        // Too few lift points.
        assert_eq!(
            solver.lifting_analysis(
                &LiftableBody {
                    mass_properties: MassProperties {
                        mass_kg: 1.0,
                        cog: Vector3::ZERO
                    }
                },
                100.0,
                200.0,
                &[Vector3::ZERO],
                4.0
            ),
            Err(StructuralError::TooFewLiftPoints)
        );
    }

    #[test]
    fn slipway_pressure_screening() {
        let solver = ConstructionStructuralSolver::new(PartialStructure::default(), 355.0);
        let vessel = VesselProject::new(
            tpt_yard_core::ProjectId(1),
            "Barge",
            tpt_yard_core::VesselType::Sea(tpt_yard_core::SeaVesselType::FishingVessel),
            ConstructionMethod::SeaSlipwayLaunch,
            vec![tpt_yard_core::BuildPhase::new(
                tpt_yard_core::PhaseId(1),
                "Complete",
                1.0,
            )],
        )
        .unwrap();
        let weight = MassProperties {
            mass_kg: 5_000_000.0, // 5000 t
            cog: Vector3::new(60.0, 0.0, 6.0),
        };
        // Ways: 100 m × 4 m = 400 m² → 49050 kN / 400 = ~122 kPa. Fine.
        let ok = solver
            .launch_analysis(
                &vessel,
                &weight,
                LaunchCase::Slipway {
                    slope_deg: 3.0,
                    way_length_m: 100.0,
                    way_width_m: 4.0,
                },
            )
            .unwrap();
        assert!(ok.within_limits);
        assert!((ok.max_pressure_mpa - 0.1226).abs() < 0.001);

        // Tiny ways → over-pressure, flagged.
        let bad = solver
            .launch_analysis(
                &vessel,
                &weight,
                LaunchCase::Slipway {
                    slope_deg: 3.0,
                    way_length_m: 10.0,
                    way_width_m: 1.0,
                },
            )
            .unwrap();
        assert!(!bad.within_limits);
        assert!(bad.max_pressure_mpa > solver.allowable_ground_pressure_mpa);
    }

    #[test]
    fn no_steel_yet_is_reported() {
        let solver = ConstructionStructuralSolver::new(gallows(), 355.0);
        assert!(matches!(
            solver.analyze_at_phase(PhaseId(0), &[ConstructionLoad::Gravity]),
            Err(StructuralError::Fem(FemError::NoActiveElements))
        ));
    }
}

#[cfg(test)]
mod review_8a17_tests {
    use super::*;

    fn gallows() -> PartialStructure {
        PartialStructure {
            nodes: vec![
                Vector3::new(0.0, 0.0, 4.0),
                Vector3::new(0.0, 0.0, 0.0),
                Vector3::new(3.0, 0.0, 4.0),
            ],
            elements: vec![
                PartialElement {
                    nodes: [1, 0],
                    area_m2: 0.01,
                    youngs_modulus_gpa: 210.0,
                    density_kg_m3: 7850.0,
                    erected_at: PhaseId(1),
                },
                PartialElement {
                    nodes: [0, 2],
                    area_m2: 0.005,
                    youngs_modulus_gpa: 210.0,
                    density_kg_m3: 7850.0,
                    erected_at: PhaseId(1),
                },
                PartialElement {
                    nodes: [1, 2],
                    area_m2: 0.004,
                    youngs_modulus_gpa: 210.0,
                    density_kg_m3: 7850.0,
                    erected_at: PhaseId(2),
                },
            ],
            supports: vec![
                Support::pinned(1),
                Support {
                    node: 0,
                    fix_x: true,
                    fix_y: true,
                    fix_z: false,
                },
                Support {
                    node: 2,
                    fix_x: false,
                    fix_y: true,
                    fix_z: false,
                },
            ],
        }
    }

    fn bar(radius: f64) -> ConstructionStructuralSolver {
        let s = PartialStructure {
            nodes: vec![Vector3::ZERO, Vector3::new(4.0, 0.0, 0.0)],
            elements: vec![PartialElement {
                nodes: [0, 1],
                area_m2: 0.001,
                youngs_modulus_gpa: 210.0,
                density_kg_m3: 0.0,
                erected_at: PhaseId(1),
            }],
            supports: vec![
                Support::pinned(0),
                Support {
                    node: 1,
                    fix_x: false,
                    fix_y: true,
                    fix_z: true,
                },
            ],
        };
        ConstructionStructuralSolver::new(s, 355.0).with_buckling(BucklingSpec {
            yield_mpa: 355.0,
            radii_of_gyration_m: vec![radius],
            end_fixity: EndFixity::PinnedPinned,
        })
    }

    fn body(mass_kg: f64, x: f64, y: f64) -> LiftableBody {
        LiftableBody {
            mass_properties: MassProperties {
                mass_kg,
                cog: Vector3::new(x, y, 0.0),
            },
        }
    }

    /// Regression: `Gravity` used to be a no-op (self weight applied
    /// whenever density > 0).
    #[test]
    fn gravity_load_controls_self_weight() {
        let solver = ConstructionStructuralSolver::new(gallows(), 355.0);
        let none = solver.analyze_at_phase(PhaseId(2), &[]).unwrap();
        assert_eq!(none.max_axial_stress_mpa, 0.0, "no loads, no stress");
        let grav = solver
            .analyze_at_phase(PhaseId(2), &[ConstructionLoad::Gravity])
            .unwrap();
        assert!(grav.max_axial_stress_mpa > 0.0);

        // A pick without Gravity is the pure pick; with Gravity it is more.
        let pick = ConstructionLoad::CraneLoad {
            capacity_kn: 100.0,
            dynamic_factor: 1.0,
            node: 2,
        };
        let a = solver.analyze_at_phase(PhaseId(2), &[pick]).unwrap();
        let b = solver
            .analyze_at_phase(PhaseId(2), &[ConstructionLoad::Gravity, pick])
            .unwrap();
        assert!((a.max_axial_stress_mpa - b.max_axial_stress_mpa).abs() > 1e-6);
    }

    #[test]
    fn non_positive_or_nan_allowable_is_rejected() {
        for bad in [0.0, -355.0, f64::NAN, f64::INFINITY] {
            let solver = ConstructionStructuralSolver::new(gallows(), bad);
            assert!(
                matches!(
                    solver.analyze_at_phase(PhaseId(2), &[ConstructionLoad::Gravity]),
                    Err(StructuralError::InvalidInput(_))
                ),
                "allowable {bad} must be rejected"
            );
        }
    }

    /// Regression: the 2-point tip check used the AABB, so a diagonal pick
    /// with the CoG at the empty corner passed.
    #[test]
    fn two_point_tip_check_uses_the_segment() {
        let solver = ConstructionStructuralSolver::new(PartialStructure::default(), 355.0);
        let lifts = [Vector3::new(0.0, 0.0, 0.0), Vector3::new(10.0, 10.0, 0.0)];
        let off = solver
            .lifting_analysis(&body(10_000.0, 10.0, 0.0), 1000.0, 2000.0, &lifts, 8.0)
            .unwrap();
        assert!(!off.safe, "CoG at the AABB corner is off the lift line");
        assert!(off.notes.iter().any(|n| n.contains("tip")));
        let on = solver
            .lifting_analysis(&body(10_000.0, 5.0, 5.0), 1000.0, 2000.0, &lifts, 8.0)
            .unwrap();
        assert!(
            !on.notes.iter().any(|n| n.contains("tip")),
            "{:?}",
            on.notes
        );
        // Collinear 3-point set: on the line passes, off the line tips.
        let line = [
            Vector3::new(0.0, 0.0, 0.0),
            Vector3::new(5.0, 0.0, 0.0),
            Vector3::new(10.0, 0.0, 0.0),
        ];
        let ok = solver
            .lifting_analysis(&body(10_000.0, 4.0, 0.0), 1000.0, 2000.0, &line, 8.0)
            .unwrap();
        assert!(
            !ok.notes.iter().any(|n| n.contains("tip")),
            "{:?}",
            ok.notes
        );
        let bad = solver
            .lifting_analysis(&body(10_000.0, 4.0, 1.0), 1000.0, 2000.0, &line, 8.0)
            .unwrap();
        assert!(bad.notes.iter().any(|n| n.contains("tip")));
    }

    /// Hand-derived: rectangle corners (0,0) (10,0) (0,8) (10,8), CoG
    /// (7.5, 4). By symmetry s(0,*) = a, s(10,*) = b, 2a+2b = 1 and the
    /// x moment gives 20 b = 7.5 -> b = 0.375, a = 0.125. The old
    /// inverse-distance weights were not statics.
    #[test]
    fn four_point_shares_satisfy_statics() {
        let lifts = [
            Vector3::new(0.0, 0.0, 0.0),
            Vector3::new(10.0, 0.0, 0.0),
            Vector3::new(0.0, 8.0, 0.0),
            Vector3::new(10.0, 8.0, 0.0),
        ];
        let sh = sling_load_shares(Vector3::new(7.5, 4.0, 0.0), &lifts);
        for (got, want) in sh.iter().zip([0.125, 0.375, 0.125, 0.375]) {
            assert!((got - want).abs() < 1e-9, "{sh:?}");
        }
        // Corner CoG (9.5, 7.5): the unconstrained solution is negative at
        // (0,0); non-negativity pins it to 0 and the remaining three
        // points are the barycentric weights [0, 0.0625, 0.05, 0.8875].
        let sh = sling_load_shares(Vector3::new(9.5, 7.5, 0.0), &lifts);
        for (got, want) in sh.iter().zip([0.0, 0.0625, 0.05, 0.8875]) {
            assert!((got - want).abs() < 1e-9, "{sh:?}");
        }
    }

    #[test]
    fn many_point_shares_balance_force_and_moment() {
        let pts = [
            (0.0, 0.0),
            (10.0, 0.0),
            (12.0, 6.0),
            (5.0, 10.0),
            (-2.0, 5.0),
        ];
        let lifts: Vec<Vector3> = pts.iter().map(|&(x, y)| Vector3::new(x, y, 0.0)).collect();
        for cog in [(5.0, 4.5), (1.0, 4.0), (9.0, 5.0), (5.0, 8.0)] {
            let sh = sling_load_shares(Vector3::new(cog.0, cog.1, 0.0), &lifts);
            assert!(sh.iter().all(|&s| s >= 0.0), "{sh:?}");
            assert!((sh.iter().sum::<f64>() - 1.0).abs() < 1e-9);
            let mx: f64 = sh.iter().zip(&pts).map(|(s, p)| s * (p.0 - cog.0)).sum();
            let my: f64 = sh.iter().zip(&pts).map(|(s, p)| s * (p.1 - cog.1)).sum();
            assert!(mx.abs() < 1e-9 && my.abs() < 1e-9, "cog {cog:?}: {mx} {my}");
        }
    }

    /// DAF scales the pick weight; the plain method is DAF 1.0. Hand:
    /// 100 t x 9.81 x 1.25 x 1.05 / 1000 / 2000 kN = 0.64378.
    #[test]
    fn dynamic_amplification_factor_scales_the_pick() {
        let solver = ConstructionStructuralSolver::new(PartialStructure::default(), 355.0);
        let lifts = [Vector3::new(0.0, 0.0, 0.0), Vector3::new(10.0, 0.0, 0.0)];
        let b = body(100_000.0, 5.0, 0.0);
        let stat = solver
            .lifting_analysis(&b, 1000.0, 2000.0, &lifts, 4.0)
            .unwrap();
        let same = solver
            .lifting_analysis_with(&b, 1000.0, 2000.0, &lifts, 4.0, 1.0)
            .unwrap();
        assert_eq!(stat, same);
        let dyn_ = solver
            .lifting_analysis_with(&b, 1000.0, 2000.0, &lifts, 4.0, 1.25)
            .unwrap();
        assert!((dyn_.sling_loads_kn[0] / stat.sling_loads_kn[0] - 1.25).abs() < 1e-9);
        assert!((dyn_.crane_utilization - 0.643_781_25).abs() < 1e-6);
        for bad in [0.9, f64::NAN, f64::INFINITY] {
            assert_eq!(
                solver.lifting_analysis_with(&b, 1000.0, 2000.0, &lifts, 4.0, bad),
                Err(StructuralError::OutOfRange)
            );
        }
        // NaN physical inputs are rejected too (a `<= 0.0` guard passes NaN).
        assert_eq!(
            solver.lifting_analysis(&body(f64::NAN, 5.0, 0.0), 1000.0, 2000.0, &lifts, 4.0),
            Err(StructuralError::OutOfRange)
        );
    }

    /// `WindDrag` scales the wind force by Cd x Kz; factors of 1 reproduce
    /// the plain `Wind` load (the system is linear and carries no gravity
    /// without a Gravity load).
    #[test]
    fn wind_drag_and_height_factors_scale_the_force() {
        let solver = ConstructionStructuralSolver::new(gallows(), 355.0);
        let wind = |cd: f64, kz: f64| ConstructionLoad::WindDrag {
            speed_ms: 20.0,
            direction_deg: 0.0,
            exposed_area_m2: 10.0,
            application_node: 2,
            drag_coefficient: cd,
            height_factor: kz,
        };
        let base = solver
            .analyze_at_phase(
                PhaseId(2),
                &[ConstructionLoad::Wind {
                    speed_ms: 20.0,
                    direction_deg: 0.0,
                    exposed_area_m2: 10.0,
                    application_node: 2,
                }],
            )
            .unwrap();
        let unit = solver
            .analyze_at_phase(PhaseId(2), &[wind(1.0, 1.0)])
            .unwrap();
        assert!((unit.max_axial_stress_mpa - base.max_axial_stress_mpa).abs() < 1e-9);
        let scaled = solver
            .analyze_at_phase(PhaseId(2), &[wind(1.3, 1.2)])
            .unwrap();
        assert!(
            (scaled.max_axial_stress_mpa / base.max_axial_stress_mpa - 1.56).abs() < 1e-9,
            "{} vs {}",
            scaled.max_axial_stress_mpa,
            base.max_axial_stress_mpa
        );
        for bad in [0.0, -1.0, f64::NAN] {
            assert!(matches!(
                solver.analyze_at_phase(PhaseId(2), &[wind(bad, 1.0)]),
                Err(StructuralError::InvalidInput(_))
            ));
            assert!(matches!(
                solver.analyze_at_phase(PhaseId(2), &[wind(1.0, bad)]),
                Err(StructuralError::InvalidInput(_))
            ));
        }
    }

    /// Euler governs a slender strut: r = 25 mm on a 4 m pin-pin member is
    /// lambda = 160 > lambda_p = pi sqrt(210000/355) = 76.4, so
    /// sigma_cr = pi^2 x 210000 / 160^2 = 80.96 MPa. A 100 kN push is
    /// 100 MPa: 0.28 of the 355 MPa allowable (old verdict: pass) but
    /// 1.235 of the Euler capacity (fail).
    #[test]
    fn slender_compression_member_buckles_before_yield() {
        let push = |kn: f64| ConstructionLoad::Docking {
            force_kn: kn,
            node: 1,
        };
        let solver = bar(0.025);
        let r = solver.analyze_at_phase(PhaseId(1), &[push(100.0)]).unwrap();
        assert!(r.max_axial_stress_mpa / 355.0 < 0.3);
        assert!(!r.passed, "{:?}", r.notes);
        assert!(
            (r.max_utilization - 1.2352).abs() < 0.01,
            "{}",
            r.max_utilization
        );
        assert!(r.notes.iter().any(|n| n.contains("Euler")));
        // The same magnitude in tension does not buckle.
        let t = solver
            .analyze_at_phase(PhaseId(1), &[push(-100.0)])
            .unwrap();
        assert!(t.passed, "{:?}", t.notes);
        // A stocky member (r = 0.2 m, lambda = 20) is yield-governed and
        // passes: 100 MPa < 355.
        let s = bar(0.2)
            .analyze_at_phase(PhaseId(1), &[push(100.0)])
            .unwrap();
        assert!(s.passed, "{:?}", s.notes);
        // Without buckling data the check is stress-only and says so.
        let mut plain = bar(0.025);
        plain.buckling = None;
        let p = plain.analyze_at_phase(PhaseId(1), &[push(100.0)]).unwrap();
        assert!(p.passed);
        assert!(p.notes.iter().any(|n| n.contains("no buckling data")));
        // Bad section data is an error, not a silent pass.
        assert!(matches!(
            bar(f64::NAN).analyze_at_phase(PhaseId(1), &[push(100.0)]),
            Err(StructuralError::InvalidInput(_))
        ));
    }

    /// Regression (8B13): a NaN load value used to flow into the solver.
    #[test]
    fn non_finite_load_values_are_rejected() {
        let solver = ConstructionStructuralSolver::new(gallows(), 355.0);
        for load in [
            ConstructionLoad::CraneLoad {
                capacity_kn: f64::NAN,
                dynamic_factor: 1.0,
                node: 2,
            },
            ConstructionLoad::Docking {
                force_kn: f64::INFINITY,
                node: 2,
            },
            ConstructionLoad::Hydrostatic {
                pressure_kpa: 1.0,
                area_m2: f64::NAN,
                node: 2,
            },
            ConstructionLoad::Wind {
                speed_ms: f64::NAN,
                direction_deg: 0.0,
                exposed_area_m2: 10.0,
                application_node: 2,
            },
        ] {
            assert!(
                matches!(
                    solver.analyze_at_phase(PhaseId(2), &[load]),
                    Err(StructuralError::InvalidInput(_))
                ),
                "{load:?}"
            );
        }
        // A NaN element area is a model error, not a NaN stress.
        let mut s = gallows();
        s.elements[2].area_m2 = f64::NAN;
        let solver = ConstructionStructuralSolver::new(s, 355.0);
        assert!(solver
            .analyze_at_phase(PhaseId(2), &[ConstructionLoad::Gravity])
            .is_err());
    }

    #[test]
    fn launch_tipping_is_not_reported_as_a_pass() {
        let solver = ConstructionStructuralSolver::new(PartialStructure::default(), 355.0);
        let vessel = VesselProject::new(
            tpt_yard_core::ProjectId(1),
            "Barge",
            tpt_yard_core::VesselType::Sea(tpt_yard_core::SeaVesselType::FishingVessel),
            tpt_yard_core::ConstructionMethod::SeaSlipwayLaunch,
            vec![tpt_yard_core::BuildPhase::new(
                tpt_yard_core::PhaseId(1),
                "Complete",
                1.0,
            )],
        )
        .unwrap();
        let weight = MassProperties {
            mass_kg: 5_000_000.0,
            cog: Vector3::new(60.0, 0.0, 6.0),
        };
        let r = solver
            .launch_analysis(
                &vessel,
                &weight,
                LaunchCase::Slipway {
                    slope_deg: 3.0,
                    way_length_m: 100.0,
                    way_width_m: 4.0,
                },
            )
            .unwrap();
        assert_eq!(r.tipping_margin, None);
        let nan_weight = MassProperties {
            mass_kg: f64::NAN,
            cog: Vector3::ZERO,
        };
        assert!(solver
            .launch_analysis(
                &vessel,
                &nan_weight,
                LaunchCase::Slipway {
                    slope_deg: 3.0,
                    way_length_m: 100.0,
                    way_width_m: 4.0,
                },
            )
            .is_err());
    }
}

#[cfg(test)]
mod structure_loader_tests {
    use super::*;

    const DOC: &str = r#"{
        "nodes": [[0,0,0], [4,0,0], [8,0,0]],
        "elements": [
            {"nodes":[0,1], "area_m2":0.01, "youngs_modulus_gpa":210,
             "density_kg_m3":7850, "erected_at_phase":1},
            {"nodes":[1,2], "area_m2":0.01, "youngs_modulus_gpa":210,
             "density_kg_m3":0, "erected_at_phase":2}
        ],
        "supports": [{"node":0, "fix_x":true, "fix_y":true, "fix_z":true},
                     {"node":1, "fix_x":false, "fix_y":true, "fix_z":true}],
        "loads": {"crane": {"capacity_kn":800, "dynamic_factor":1.15, "node":1}}
    }"#;

    #[test]
    fn structure_json_loads_all_pieces() {
        let v = tpt_yard_core::json::Value::parse(DOC).expect("parses");
        let loaded = PartialStructure::from_json_with_loads(&v).expect("loads");
        assert_eq!(loaded.structure.nodes.len(), 3);
        assert_eq!(loaded.structure.elements.len(), 2);
        assert_eq!(loaded.structure.elements[0].erected_at, PhaseId(1));
        assert_eq!(loaded.structure.elements[1].erected_at, PhaseId(2));
        // Pin + the transverse guide at node 1.
        assert_eq!(loaded.structure.supports.len(), 2);
        // Gravity is implicit (default true) + the crane load.
        assert_eq!(loaded.loads.len(), 2);
        assert!(matches!(loaded.loads[0], ConstructionLoad::Gravity));
        assert!(matches!(
            loaded.loads[1],
            ConstructionLoad::CraneLoad { capacity_kn, dynamic_factor, node }
                if capacity_kn == 800.0 && dynamic_factor == 1.15 && node == 1
        ));

        // The loaded structure actually solves end to end at phase 1
        // (one segment, gravity + crane at node 1).
        let solver = ConstructionStructuralSolver::new(loaded.structure.clone(), 355.0);
        let result = solver
            .analyze_at_phase(PhaseId(1), &loaded.loads)
            .expect("phase 1 solves");
        assert!(result.active_members == 1);
        assert!(result.passed || result.max_utilization > 0.0);
    }

    #[test]
    fn structure_json_defaults_and_strictness() {
        // No "loads" key at all: gravity only.
        let minimal = r#"{
            "nodes": [[0,0,0],[1,0,0]],
            "elements": [{"nodes":[0,1],"area_m2":0.01,
                          "youngs_modulus_gpa":210,"density_kg_m3":0,
                          "erected_at_phase":1}],
            "supports": [{"node":0,"fix_x":true,"fix_y":true,"fix_z":true}]
        }"#;
        let v = tpt_yard_core::json::Value::parse(minimal).unwrap();
        let loaded = PartialStructure::from_json_with_loads(&v).unwrap();
        assert_eq!(loaded.loads.len(), 1);
        assert!(matches!(loaded.loads[0], ConstructionLoad::Gravity));

        // gravity: false removes it.
        let with_false =
            minimal.replace("\"supports\"", "\"loads\":{\"gravity\":false},\"supports\"");
        let v = tpt_yard_core::json::Value::parse(&with_false).unwrap();
        let loaded = PartialStructure::from_json_with_loads(&v).unwrap();
        assert!(loaded.loads.is_empty());

        // Strictness (review 7C standards): missing field, wrong type,
        // dangling node index.
        let cases = [
            (
                minimal.replace("\"area_m2\":0.01", "\"stiffness\":0.01"),
                "missing area",
            ),
            (
                minimal.replace("\"area_m2\":0.01", "\"area_m2\":\"big\""),
                "wrong type",
            ),
            (
                minimal.replace("\"nodes\":[0,1]", "\"nodes\":[0,9]"),
                "dangling node",
            ),
            (
                minimal.replace("\"erected_at_phase\":1", "\"erected_at_phase\":true"),
                "wrong phase type",
            ),
            (
                minimal.replace("\"fix_x\":true", "\"fix_x\":\"yes\""),
                "wrong flag type",
            ),
        ];
        for (text, what) in cases {
            let v = tpt_yard_core::json::Value::parse(&text).expect("still parses");
            assert!(
                PartialStructure::from_json_with_loads(&v).is_err(),
                "{what} must be rejected"
            );
        }
    }
}
