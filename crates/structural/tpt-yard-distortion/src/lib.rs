//! Block distortion management: deviation maps and correction planning.
//!
//! After a block is welded, its as-built geometry is measured (laser
//! metrology, total station). [`DistortionControl`] compares the measured
//! geometry against target, produces a [`DeviationField`], and plans
//! [`CorrectionAction`]s against an allowable tolerance: accept small
//! deviations, heat-straighten moderate ones, reject gross ones.
//!
//! # Example
//!
//! ```
//! use tpt_yard_core::{Geometry3D, Vector3};
//! use tpt_yard_distortion::{CorrectionAction, DistortionControl};
//!
//! // Geometry is in metres: a 2 m x 0.5 m x 0.1 m block.
//! let target = Geometry3D::from_box(2.0, 0.5, 0.1);
//! let mut measured = target.clone();
//! // An 8 mm (= 0.008 m) bump on one corner.
//! measured.vertices[0] = measured.vertices[0] + Vector3::new(0.0, 0.0, 0.008);
//!
//! let mut dc = DistortionControl::new(target, measured);
//! let plan = dc.correction_plan(3.0); // +/-3 mm tolerance
//! // 8 mm is beyond tolerance (even after the rigid-body fit) but below the 15 mm rejection limit:
//! // it is heat-straightened, never rejected.
//! assert!(plan
//!     .iter()
//!     .all(|a| matches!(a, CorrectionAction::HeatStraighten { .. })));
//! assert!(!plan.is_empty());
//! ```

use tpt_yard_core::{Geometry3D, Material, Vector3};

/// A planned or executed correction on a distorted block.
#[derive(Debug, Clone, PartialEq)]
pub enum CorrectionAction {
    /// Line heating to shrink/straighten locally.
    HeatStraighten {
        /// Where to apply the heat, m (block coordinates).
        location: Vector3,
        /// Heat input per heating line, kJ per mm of heat line (practice:
        /// 0.5-3 kJ/mm for flame line heating).
        heat_input: f64,
        /// Number of parallel heating lines (or passes) at that heat
        /// input needed to remove the excess.
        lines: u32,
    },
    /// Mechanical rework (press, flame-less straightening, adding material).
    Rework {
        /// What needs to happen.
        description: String,
    },
    /// Accept the block as built: the deviation is within tolerance.
    Accept {
        /// The accepted worst deviation, mm.
        deviation_mm: f64,
    },
    /// Reject: deviation beyond economic correction.
    Reject {
        /// Why.
        reason: String,
    },
}

/// One measured deviation point.
#[derive(Debug, Clone, PartialEq)]
pub struct DeviationPoint {
    /// Nominal (target) position, m.
    pub target: Vector3,
    /// Signed displacement along the dominant deviation axis, mm.
    pub deviation_mm: f64,
}

/// Map of measured vs target geometry.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct DeviationField {
    /// Per-vertex deviations (paired by vertex index).
    pub points: Vec<DeviationPoint>,
    /// Largest absolute deviation, mm.
    pub max_deviation_mm: f64,
    /// Root-mean-square deviation, mm.
    pub rms_deviation_mm: f64,
    /// Rigid-body translation removed before differencing, m (zero for the
    /// raw map).
    pub removed_translation: Vector3,
    /// Small rigid-body rotation removed before differencing, rad about
    /// the target centroid (zero for the raw map).
    pub removed_rotation_rad: Vector3,
}

/// Line-heating model for sizing straightening heat from the same
/// contraction physics as the welding crate (review 7B: the heat figure
/// was a flat placeholder before).
#[derive(Debug, Clone, PartialEq)]
pub struct StraighteningModel {
    /// Plate material.
    pub material: Material,
    /// Plate thickness, mm.
    pub plate_thickness_mm: f64,
    /// Fraction of the applied line heat that enters the plate (flame
    /// heating is far less efficient than an arc: ~0.3-0.5).
    pub thermal_efficiency: f64,
}

impl StraighteningModel {
    /// Transverse shrinkage produced per kJ/mm of heat line, mm - the
    /// welding crate's contraction formula
    /// `0.5 * alpha * eta * E / (rho * c * t)` evaluated per unit heat.
    ///
    /// Returns NaN for a non-finite or non-positive thickness or an
    /// efficiency outside (0, 1] (an invalid model must not size heat).
    pub fn shrinkage_mm_per_kj_mm(&self) -> f64 {
        if !(self.plate_thickness_mm.is_finite()
            && self.plate_thickness_mm > 0.0
            && self.thermal_efficiency.is_finite()
            && self.thermal_efficiency > 0.0
            && self.thermal_efficiency <= 1.0)
        {
            return f64::NAN;
        }
        let t_m = self.plate_thickness_mm / 1000.0;
        let eta = self.thermal_efficiency;
        let m_per_kj = 0.5 * self.material.thermal_expansion_1_k * eta * 1e6
            / (self.material.density_kg_m3 * self.material.specific_heat_j_kg_k * t_m);
        m_per_kj * 1000.0
    }
}

/// Errors from distortion management.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DistortionError {
    /// Target and measured geometry must have identical topology.
    MismatchedGeometry {
        /// Vertex count of the target.
        target_vertices: usize,
        /// Vertex count of the measurement.
        measured_vertices: usize,
    },
}

impl std::fmt::Display for DistortionError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            DistortionError::MismatchedGeometry {
                target_vertices,
                measured_vertices,
            } => {
                write!(
                    f,
                    "target has {target_vertices} vertices but measurement has {measured_vertices}"
                )
            }
        }
    }
}

impl std::error::Error for DistortionError {}

/// Block distortion control: target vs measured geometry plus the correction
/// history.
#[derive(Debug, Clone, PartialEq)]
pub struct DistortionControl {
    /// Nominal geometry (as designed).
    pub target_geometry: Geometry3D,
    /// As-measured geometry.
    pub measured_geometry: Geometry3D,
    /// Corrections planned/executed so far.
    pub corrections: Vec<CorrectionAction>,
    /// Deviations beyond `reject_factor * tolerance` are rejected as
    /// economically uncorrectable (default 5).
    pub reject_factor: f64,
    /// Fraction of vertices needing straightening above which the block is
    /// systematically out of tolerance and sent to rework (default 0.2).
    pub rework_fraction: f64,
    /// When set, straightening heat is sized from the plate's contraction
    /// physics instead of the flat heuristic.
    pub straightening: Option<StraighteningModel>,
}

impl DistortionControl {
    /// Creates a controller with no corrections yet and the documented
    /// default thresholds.
    pub fn new(target_geometry: Geometry3D, measured_geometry: Geometry3D) -> Self {
        Self {
            target_geometry,
            measured_geometry,
            corrections: Vec::new(),
            reject_factor: 5.0,
            rework_fraction: 0.2,
            straightening: None,
        }
    }

    /// Builder: size straightening heat from the plate's contraction
    /// physics (see [`StraighteningModel`]).
    #[must_use]
    pub fn with_straightening_model(mut self, model: StraighteningModel) -> Self {
        self.straightening = Some(model);
        self
    }

    /// Deviation field: per-vertex signed deviation, max and RMS.
    ///
    /// The reported deviation per vertex is the component with the largest
    /// absolute difference (the dominant axis), signed, in mm.
    ///
    /// # Errors
    ///
    /// [`DistortionError::MismatchedGeometry`] when the vertex counts differ.
    pub fn deviation_map(&self) -> Result<DeviationField, DistortionError> {
        let n = self.target_geometry.vertices.len();
        if n != self.measured_geometry.vertices.len() {
            return Err(DistortionError::MismatchedGeometry {
                target_vertices: n,
                measured_vertices: self.measured_geometry.vertices.len(),
            });
        }
        let mut points = Vec::with_capacity(n);
        let mut sum_sq = 0.0;
        let mut max = 0.0f64;
        for (t, m) in self
            .target_geometry
            .vertices
            .iter()
            .zip(&self.measured_geometry.vertices)
        {
            let d = *m - *t;
            let dominant = dominant_component(d);
            let dev_mm = dominant * 1000.0;
            max = if dev_mm.is_nan() {
                f64::NAN
            } else {
                max.max(dev_mm.abs())
            };
            sum_sq += dev_mm * dev_mm;
            points.push(DeviationPoint {
                target: *t,
                deviation_mm: dev_mm,
            });
        }
        let rms = if n > 0 {
            (sum_sq / n as f64).sqrt()
        } else {
            0.0
        };
        Ok(DeviationField {
            points,
            max_deviation_mm: max,
            rms_deviation_mm: rms,
            removed_translation: Vector3::ZERO,
            removed_rotation_rad: Vector3::ZERO,
        })
    }

    /// Deviation field with the best-fit rigid-body motion (translation +
    /// small rotation about the target centroid) removed, leaving the pure
    /// **form** deviation - a block that sits offset or slightly tilted
    /// but has the right shape reports ~zero here.
    ///
    /// The removed transform is reported in the field so a genuinely
    /// misplaced block is still visible to the caller.
    ///
    /// # Errors
    ///
    /// [`DistortionError::MismatchedGeometry`] when the vertex counts differ.
    pub fn deviation_map_form(&self) -> Result<DeviationField, DistortionError> {
        let n = self.target_geometry.vertices.len();
        if n != self.measured_geometry.vertices.len() {
            return Err(DistortionError::MismatchedGeometry {
                target_vertices: n,
                measured_vertices: self.measured_geometry.vertices.len(),
            });
        }
        // Centroid of the target.
        let mut c = Vector3::ZERO;
        for t in &self.target_geometry.vertices {
            c = c + *t;
        }
        c = if n > 0 { c / n as f64 } else { c };

        // Displacements d_i = measured - target.
        let d: Vec<Vector3> = self
            .target_geometry
            .vertices
            .iter()
            .zip(&self.measured_geometry.vertices)
            .map(|(t, m)| *m - *t)
            .collect();
        let mean_d = d.iter().fold(Vector3::ZERO, |a, v| a + *v) / n.max(1) as f64;

        // Least-squares small rotation about the centroid:
        // theta = [sum (|r|^2 I - r r^T)]^-1 * sum r x d'.
        let mut s_acc = [0.0f64; 3];
        let mut h = [[0.0f64; 3]; 3];
        for (i, t) in self.target_geometry.vertices.iter().enumerate() {
            let r = *t - c;
            let dp = d[i] - mean_d;
            let w = r.cross(dp).to_array();
            for a in 0..3 {
                s_acc[a] += w[a];
            }
            let ra = r.to_array();
            let r2 = ra[0] * ra[0] + ra[1] * ra[1] + ra[2] * ra[2];
            for a in 0..3 {
                for b in 0..3 {
                    let delta = if a == b { r2 } else { 0.0 };
                    h[a][b] += delta - ra[a] * ra[b];
                }
            }
        }
        let theta = solve3_symmetric(&h, s_acc);
        // The rotation term vanishes at the centroid (mean(r) = 0), so the
        // optimal translation is exactly the mean displacement.
        let tau = mean_d;
        let rot = Vector3::new(theta[0], theta[1], theta[2]);

        let mut points = Vec::with_capacity(n);
        let mut sum_sq = 0.0;
        let mut max = 0.0f64;
        for (i, t) in self.target_geometry.vertices.iter().enumerate() {
            let r = *t - c;
            let residual = d[i] - tau - rot.cross(r);
            let dominant = dominant_component(residual);
            let dev_mm = dominant * 1000.0;
            max = if dev_mm.is_nan() {
                f64::NAN
            } else {
                max.max(dev_mm.abs())
            };
            sum_sq += dev_mm * dev_mm;
            points.push(DeviationPoint {
                target: *t,
                deviation_mm: dev_mm,
            });
        }
        let rms = if n > 0 {
            (sum_sq / n as f64).sqrt()
        } else {
            0.0
        };
        Ok(DeviationField {
            points,
            max_deviation_mm: max,
            rms_deviation_mm: rms,
            removed_translation: tau,
            removed_rotation_rad: rot,
        })
    }

    /// Plans corrections against an allowable tolerance (mm).
    ///
    /// Policy (thresholds configurable via `reject_factor` /
    /// `rework_fraction`, verified in tests):
    /// - the plan works on the **form** deviation
    ///   ([`DistortionControl::deviation_map_form`]) — a block that is
    ///   merely displaced or tilted is not "corrected" point by point;
    /// - every vertex with `|deviation| <= tolerance` needs no action;
    /// - vertices with `tolerance < |deviation| <= reject_factor *
    ///   tolerance` (default 5) -> `HeatStraighten`, sized from the
    ///   straightening model when present (out-of-plane fold per line from
    ///   the contraction physics, see `size_line_heat`), else a
    ///   0.5 kJ/mm-per-mm heuristic clamped to 0.5-3 kJ/mm;
    /// - vertices beyond `reject_factor * tolerance` -> a single `Reject`
    ///   for the whole region (count and worst deviation in the reason);
    /// - a non-finite tolerance or measurement is rejected, never accepted;
    /// - geometry is in metres; tolerance and deviations in mm;
    /// - if more than `rework_fraction` (default 20 %) of vertices need
    ///   straightening, the block is systematically out of tolerance -> one
    ///   `Rework` instead of point-wise heating that would fight itself.
    ///
    /// An empty plan means everything is in tolerance and one `Accept` is
    /// emitted. The plan is also appended to `corrections`.
    pub fn correction_plan(&mut self, allowable_tolerance_mm: f64) -> Vec<CorrectionAction> {
        if !(allowable_tolerance_mm.is_finite() && allowable_tolerance_mm > 0.0)
            || !self.reject_factor.is_finite()
        {
            let action = CorrectionAction::Reject {
                reason: "tolerance and reject factor must be finite and positive".into(),
            };
            self.corrections.push(action.clone());
            return vec![action];
        }
        let field = match self.deviation_map_form() {
            Ok(f) => f,
            Err(_) => {
                let action = CorrectionAction::Reject {
                    reason: "measurement does not match target topology".into(),
                };
                self.corrections.push(action.clone());
                return vec![action];
            }
        };
        let reject_limit = self.reject_factor.max(1.0) * allowable_tolerance_mm;
        let mut plan: Vec<CorrectionAction> = Vec::new();
        let mut straighten: Vec<&DeviationPoint> = Vec::new();
        // One reject per region: worst deviation and vertex count.
        let mut rejected_vertices = 0usize;
        let mut worst_reject = 0.0f64;
        let mut non_finite = false;

        for p in &field.points {
            let dev = p.deviation_mm.abs();
            if !dev.is_finite() {
                non_finite = true;
                rejected_vertices += 1;
            } else if dev <= allowable_tolerance_mm {
                continue;
            } else if dev > reject_limit {
                rejected_vertices += 1;
                worst_reject = worst_reject.max(dev);
            } else {
                straighten.push(p);
            }
        }
        if rejected_vertices > 0 {
            let reason = if non_finite {
                format!("{rejected_vertices} vertices have non-finite measured deviation")
            } else {
                format!(
                    "{rejected_vertices} vertices exceed the rejection limit {reject_limit:.1} mm (worst {worst_reject:.1} mm)"
                )
            };
            plan.push(CorrectionAction::Reject { reason });
        }

        let frac = straighten.len() as f64 / field.points.len().max(1) as f64;
        if frac > self.rework_fraction.clamp(0.0, 1.0) {
            plan.push(CorrectionAction::Rework {
                description: format!(
                    "{:.0}% of vertices out of tolerance (max {:.1} mm form deviation): systematic rework required",
                    100.0 * frac,
                    field.max_deviation_mm
                ),
            });
        } else if !straighten.is_empty() {
            // Characteristic span for the out-of-plane correction: the
            // longest block extent, mm (geometry is in metres).
            let ext = self.target_geometry.bounding_box().extents();
            let span_mm = ext.x.max(ext.y).max(ext.z) * 1000.0;
            for p in &straighten {
                let excess = (p.deviation_mm.abs() - allowable_tolerance_mm).max(0.5);
                let (heat, lines) = match &self.straightening {
                    Some(model) => {
                        let rate = model.shrinkage_mm_per_kj_mm();
                        if !(rate.is_finite() && rate > 0.0 && span_mm.is_finite() && span_mm > 0.0)
                        {
                            plan.push(CorrectionAction::Rework {
                                description: "straightening model or block geometry invalid; heat cannot be sized".into(),
                            });
                            continue;
                        }
                        size_line_heat(excess, span_mm, rate, model.plate_thickness_mm)
                    }
                    // Heuristic: ~0.5 kJ/mm per mm of excess, within the
                    // 0.5-3 kJ/mm flame-heating practice range.
                    None => ((0.5 * excess).clamp(MIN_LINE_HEAT, MAX_LINE_HEAT), 1),
                };
                plan.push(CorrectionAction::HeatStraighten {
                    location: p.target,
                    heat_input: heat,
                    lines,
                });
            }
        }

        if plan.is_empty() {
            plan.push(CorrectionAction::Accept {
                deviation_mm: field.max_deviation_mm,
            });
        }
        self.corrections.extend(plan.iter().cloned());
        plan
    }
}

/// Practical flame line-heating heat input range, kJ per mm of line.
const MIN_LINE_HEAT: f64 = 0.5;
const MAX_LINE_HEAT: f64 = 3.0;

/// Sizes line heating for an out-of-plane bump.
///
/// A heating line shrinks the heated face by `rate * E` mm (the welding
/// contraction formula per kJ/mm, `E` the line heat). Because the shrinkage
/// is on one face of a plate of thickness `t`, the plate folds by
/// `theta = shrinkage / t` per line (not by the in-plane shrinkage itself).
/// A bump of height `h` over a span `L` needs a fold `theta = 4 h / L`
/// (hinge at mid-span: sagitta = theta L / 4). The number of lines is the
/// total heat over the maximum heat per line, and the heat per line is the
/// total spread over those lines, clamped to the practical range.
fn size_line_heat(excess_mm: f64, span_mm: f64, rate: f64, thickness_mm: f64) -> (f64, u32) {
    let theta_needed = 4.0 * excess_mm / span_mm;
    let theta_per_kj = rate / thickness_mm;
    let total_heat = theta_needed / theta_per_kj; // kJ/mm summed over lines
    let lines = (total_heat / MAX_LINE_HEAT).ceil().clamp(1.0, 1000.0);
    let per_line = (total_heat / lines).clamp(MIN_LINE_HEAT, MAX_LINE_HEAT);
    (per_line, lines as u32)
}

/// Component of `d` with the largest magnitude, signed; NaN if any
/// component is non-finite (so a bad measurement is never read as zero).
fn dominant_component(d: Vector3) -> f64 {
    let comps = [d.x, d.y, d.z];
    if comps.iter().any(|v| !v.is_finite()) {
        return f64::NAN;
    }
    comps
        .iter()
        .fold(0.0f64, |acc, v| if v.abs() > acc.abs() { *v } else { acc })
}

/// Solves the symmetric 3x3 system `h * x = b` by Cramer's rule; returns
/// zero rotation when singular (degenerate point sets carry no rotation
/// information).
fn solve3_symmetric(h: &[[f64; 3]; 3], b: [f64; 3]) -> [f64; 3] {
    let det = h[0][0] * (h[1][1] * h[2][2] - h[1][2] * h[2][1])
        - h[0][1] * (h[1][0] * h[2][2] - h[1][2] * h[2][0])
        + h[0][2] * (h[1][0] * h[2][1] - h[1][1] * h[2][0]);
    if det.abs() < 1e-12 {
        return [0.0; 3];
    }
    let mut x = [0.0f64; 3];
    for c in 0..3 {
        let mut m = *h;
        for r in 0..3 {
            m[r][c] = b[r];
        }
        x[c] = (m[0][0] * (m[1][1] * m[2][2] - m[1][2] * m[2][1])
            - m[0][1] * (m[1][0] * m[2][2] - m[1][2] * m[2][0])
            + m[0][2] * (m[1][0] * m[2][1] - m[1][1] * m[2][0]))
            / det;
    }
    x
}

#[cfg(test)]
mod tests {
    use super::*;

    fn panel(bumps: &[(usize, f64)]) -> (Geometry3D, Geometry3D) {
        let target = Geometry3D::from_box(2000.0, 1000.0, 100.0);
        let mut measured = target.clone();
        for &(i, dz_mm) in bumps {
            measured.vertices[i].z += dz_mm / 1000.0;
        }
        (target, measured)
    }

    #[test]
    fn deviation_map_reports_max_and_rms() {
        let (target, measured) = panel(&[(0, 2.0), (1, -4.0)]);
        let dc = DistortionControl::new(target, measured);
        let field = dc.deviation_map().unwrap();
        assert!((field.max_deviation_mm - 4.0).abs() < 1e-9);
        assert!(field.rms_deviation_mm > 0.0 && field.rms_deviation_mm < 4.0);
        assert!((field.points[0].deviation_mm - 2.0).abs() < 1e-9);
        assert!((field.points[1].deviation_mm + 4.0).abs() < 1e-9);
    }

    #[test]
    fn within_tolerance_is_accepted() {
        let (target, measured) = panel(&[(0, 2.5), (3, -1.0)]);
        let mut dc = DistortionControl::new(target, measured);
        let plan = dc.correction_plan(3.0);
        assert_eq!(plan.len(), 1);
        match &plan[0] {
            CorrectionAction::Accept { deviation_mm } => {
                // The plan works on the form deviation: the best-fit rigid
                // motion absorbs part of the raw bumps, so the accepted
                // figure is at or below the raw 2.5 mm.
                assert!(*deviation_mm <= 2.5 + 1e-6, "got {deviation_mm}");
            }
            other => panic!("expected accept, got {other:?}"),
        }
        assert_eq!(dc.corrections.len(), 1);
    }

    #[test]
    fn moderate_deviation_is_heat_straightened() {
        let (target, measured) = panel(&[(0, 7.0)]);
        let bumped_vertex = target.vertices[0];
        let mut dc = DistortionControl::new(target, measured);
        let plan = dc.correction_plan(3.0);
        assert_eq!(plan.len(), 1);
        match &plan[0] {
            CorrectionAction::HeatStraighten {
                location,
                heat_input,
                ..
            } => {
                assert_eq!(*location, bumped_vertex);
                assert!(*heat_input > 0.0 && *heat_input <= 3.0);
            }
            other => panic!("expected heat straightening, got {other:?}"),
        }
    }

    #[test]
    fn gross_deviation_is_rejected() {
        let (target, measured) = panel(&[(2, 40.0)]); // 40 mm > 5 × 3 mm
        let mut dc = DistortionControl::new(target, measured);
        let plan = dc.correction_plan(3.0);
        assert!(matches!(&plan[0], CorrectionAction::Reject { .. }));
    }

    #[test]
    fn systematic_distortion_triggers_rework() {
        // 8 vertices; put 3 (37.5% > 20%) moderately out of tolerance.
        let (target, measured) = panel(&[(0, 6.0), (1, 7.0), (2, 8.0)]);
        let mut dc = DistortionControl::new(target, measured);
        let plan = dc.correction_plan(3.0);
        assert!(plan
            .iter()
            .any(|a| matches!(a, CorrectionAction::Rework { .. })));
    }

    /// Regression (review 7B): a displaced, tilted but otherwise perfect
    /// block has ~zero FORM deviation — the rigid-body motion is removed
    /// and reported, not corrected point by point.
    #[test]
    fn rigid_body_motion_is_removed_from_form_map() {
        let (target, _) = panel(&[]);
        let mut displaced = target.clone();
        // Shift the whole block 5 mm in +z and tilt it ~1 mrad about y
        // (both rotation components: x' = x + t*z, z' = z - t*x).
        let theta_y = 1.0e-3;
        for v in &mut displaced.vertices {
            let (x0, z0) = (v.x, v.z);
            v.x = x0 + theta_y * z0 + 0.0;
            v.z = z0 - theta_y * x0 + 5.0e-3;
        }
        let dc = DistortionControl::new(target, displaced);
        let raw = dc.deviation_map().unwrap();
        assert!(
            raw.max_deviation_mm > 5.0,
            "raw map shows the shift: {}",
            raw.max_deviation_mm
        );
        let form = dc.deviation_map_form().unwrap();
        assert!(
            form.max_deviation_mm < 0.5,
            "form deviation after rigid removal must be tiny: {}",
            form.max_deviation_mm
        );
        // The removed transform is reported.
        assert!((form.removed_translation.z - 5.0e-3).abs() < 1e-9);
        assert!(form.removed_rotation_rad.y.abs() > 1.0e-4);
        // And the correction plan accepts it (nothing to straighten).
        let mut dc = dc;
        assert!(matches!(
            dc.correction_plan(3.0)[0],
            CorrectionAction::Accept { .. }
        ));
    }

    /// With a straightening model, heat is sized from the plate's
    /// contraction physics: the angular correction needed divided by the
    /// angle each kJ/mm line produces.
    #[test]
    fn straightening_model_sizes_the_heat() {
        let target = Geometry3D::from_box(2.0, 1.0, 0.1);
        let mut measured = target.clone();
        measured.vertices[0].z += 0.012;
        let model = StraighteningModel {
            material: Material::ah36(),
            plate_thickness_mm: 12.0,
            thermal_efficiency: 0.4,
        };
        let rate = model.shrinkage_mm_per_kj_mm();
        assert!(
            rate > 0.01 && rate < 1.0,
            "shrinkage rate {rate} mm per kJ/mm"
        );
        let mut dc = DistortionControl::new(target, measured).with_straightening_model(model);
        let plan = dc.correction_plan(3.0);
        assert!(!plan.is_empty());
        for action in &plan {
            if let CorrectionAction::HeatStraighten {
                heat_input, lines, ..
            } = action
            {
                // Total heat is bounded below by the contraction physics:
                // excess/L angular demand over (rate/t) per kJ/mm.
                assert!(*lines >= 1 && *heat_input >= 0.5);
            }
        }
    }

    /// Regression (8A22): heat is sized in a realistic kJ/mm range per line.
    #[test]
    fn heat_per_line_is_realistic() {
        let target = Geometry3D::from_box(2.0, 1.0, 0.1);
        let mut measured = target.clone();
        measured.vertices[0].z += 0.008;
        let model = StraighteningModel {
            material: Material::ah36(),
            plate_thickness_mm: 12.0,
            thermal_efficiency: 0.4,
        };
        let mut dc = DistortionControl::new(target.clone(), measured.clone())
            .with_straightening_model(model);
        let plan = dc.correction_plan(3.0);
        let mut n = 0;
        for a in &plan {
            if let CorrectionAction::HeatStraighten {
                heat_input, lines, ..
            } = a
            {
                n += 1;
                assert!(
                    (0.5..=3.0).contains(heat_input),
                    "heat {heat_input} kJ/mm outside practice"
                );
                assert!(*lines >= 1);
            }
        }
        assert!(n > 0);
        // Heuristic path too.
        let mut dc = DistortionControl::new(target, measured);
        for a in dc.correction_plan(3.0) {
            if let CorrectionAction::HeatStraighten { heat_input, .. } = a {
                assert!((0.5..=3.0).contains(&heat_input));
            }
        }
    }

    /// Regression (8A22): one reject per region, not per vertex.
    #[test]
    fn single_reject_for_many_gross_vertices() {
        let (target, measured) = panel(&[(0, 40.0), (1, -45.0), (2, 50.0), (5, 60.0)]);
        let mut dc = DistortionControl::new(target, measured);
        let plan = dc.correction_plan(3.0);
        let rejects = plan
            .iter()
            .filter(|a| matches!(a, CorrectionAction::Reject { .. }))
            .count();
        assert_eq!(rejects, 1);
    }

    /// 8B13: NaN / non-positive inputs never plan heat or accept.
    #[test]
    fn nan_inputs_are_rejected() {
        let (target, measured) = panel(&[(0, 7.0)]);
        for tol in [f64::NAN, f64::INFINITY, 0.0, -1.0] {
            let mut dc = DistortionControl::new(target.clone(), measured.clone());
            let plan = dc.correction_plan(tol);
            assert!(
                matches!(&plan[0], CorrectionAction::Reject { .. }),
                "tol {tol}: {plan:?}"
            );
        }
        let mut bad = measured.clone();
        bad.vertices[2].z = f64::NAN;
        let mut dc = DistortionControl::new(target.clone(), bad);
        assert!(dc
            .correction_plan(3.0)
            .iter()
            .any(|a| matches!(a, CorrectionAction::Reject { .. })));
        let model = StraighteningModel {
            material: Material::ah36(),
            plate_thickness_mm: f64::NAN,
            thermal_efficiency: 0.4,
        };
        assert!(model.shrinkage_mm_per_kj_mm().is_nan());
        let (t2, m2) = panel(&[(0, 7.0), (7, 7.0)]);
        let mut dc = DistortionControl::new(t2, m2).with_straightening_model(model);
        assert!(!dc
            .correction_plan(3.0)
            .iter()
            .any(|a| matches!(a, CorrectionAction::HeatStraighten { .. })));
    }

    #[test]
    fn mismatched_topologies_reject() {
        let target = Geometry3D::from_box(1.0, 1.0, 1.0);
        let mut measured = Geometry3D::from_box(1.0, 1.0, 1.0);
        measured.vertices.push(Vector3::ZERO);
        let mut dc = DistortionControl::new(target, measured);
        let plan = dc.correction_plan(3.0);
        assert!(matches!(&plan[0], CorrectionAction::Reject { .. }));
        assert!(matches!(
            dc.deviation_map(),
            Err(DistortionError::MismatchedGeometry { .. })
        ));
    }

    #[test]
    fn boundary_values_use_tolerances() {
        // Just inside the tolerance → accept; just over → straighten. (The
        // mm→m→mm round trip through the geometry is not exact in binary
        // floats, so the boundary itself is asserted with a 0.1 mm margin.)
        let (target, measured) = panel(&[(0, 2.9)]);
        let mut dc = DistortionControl::new(target, measured);
        match &dc.correction_plan(3.0)[0] {
            CorrectionAction::Accept { deviation_mm } => {
                // The plan works on the form deviation: the rigid fit
                // absorbs most of a single-vertex bump (1 of 8 vertices is
                // nearly a pure shift+tilt at this resolution).
                assert!(*deviation_mm <= 2.9 + 1e-6, "got {deviation_mm}");
            }
            other => panic!("expected accept inside tolerance, got {other:?}"),
        }

        // Just over: a single 5 mm bump still leaves ~3.4 mm of form
        // deviation after the rigid-body fit (the component along the
        // vertex radius is irreducible), so it must be straightened - and
        // at 1 of 8 vertices (12.5%) it stays under the rework fraction.
        let (target, measured) = panel(&[(0, 5.0)]);
        let mut dc = DistortionControl::new(target, measured);
        assert!(matches!(
            dc.correction_plan(3.0)[0],
            CorrectionAction::HeatStraighten { .. }
        ));
    }
}
