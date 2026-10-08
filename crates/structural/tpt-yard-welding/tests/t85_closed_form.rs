//! Regression (8A21): t8/5 stays within 1 % of the closed-form Rykalin 3-D
//! value (the one used by the golden) for light through very heavy heat
//! input; the old fixed 400-sample window lost the resolution.

use tpt_yard_core::Material;
use tpt_yard_joints::{GrooveType, JointGeometry, JointKind};
use tpt_yard_welding::{WeldProcedure, WeldProcess, WeldingSimulation};

fn sim(heat: f64) -> WeldingSimulation {
    let procedure = WeldProcedure {
        process: WeldProcess::Saw,
        heat_input_kj_mm: heat,
        travel_speed_mm_s: 8.0,
        preheat_temp_c: 20.0,
        interpass_temp_c: 150.0,
        filler_metal: "S2Si2".into(),
        sequence: vec![],
    };
    let joint = JointGeometry::new(JointKind::Butt)
        .with_thickness_mm(12.0)
        .with_groove(GrooveType::V)
        .with_groove_angle_deg(60.0)
        .with_root_gap_mm(3.0)
        .with_root_face_mm(2.0);
    WeldingSimulation::new(procedure, Material::ah36(), joint)
}

#[test]
fn t85_matches_rykalin_within_one_percent() {
    for (heat, d) in [
        (3.0, 8.0),
        (12.0, 8.0),
        (60.0, 8.0),
        (300.0, 8.0),
        (60.0, 2.0),
        (300.0, 1.0),
        (300.0, 40.0),
    ] {
        let s = sim(heat);
        let q = s.net_power_w().unwrap();
        let k = s.material.conductivity_w_mk;
        let v = s.weld_procedure.travel_speed_mm_s / 1000.0;
        let t0 = s.weld_procedure.preheat_temp_c;
        let want =
            q / (2.0 * std::f64::consts::PI * k * v) * (1.0 / (500.0 - t0) - 1.0 / (800.0 - t0));
        let got = s.thermal_cycle(d).unwrap().t8_5_s.expect("t8/5");
        assert!(
            ((got - want) / want).abs() < 0.01,
            "heat {heat} d {d}: t8/5 {got} vs closed form {want}"
        );
    }
}

/// The sampled peak must match a dense scan of the analytic Rosenthal field
/// (the fixed grid missed the narrow peak for heavy heat close to the seam).
#[test]
fn peak_matches_dense_scan_for_heavy_input() {
    for (heat, d_mm) in [(300.0, 1.0), (60.0, 2.0), (12.0, 8.0), (1500.0, 3.0)] {
        let s = sim(heat);
        let q = s.net_power_w().unwrap();
        let k = s.material.conductivity_w_mk;
        let alpha = s.material.thermal_diffusivity_m2_s();
        let v = s.weld_procedure.travel_speed_mm_s / 1000.0;
        let d = d_mm / 1000.0;
        let temp = |xi: f64| {
            let r = (xi * xi + d * d).sqrt();
            20.0 + q / (2.0 * std::f64::consts::PI * k * r) * (-v * (r + xi) / (2.0 * alpha)).exp()
        };
        let mut best = 0.0f64;
        let n = 2_000_000;
        for i in 0..=n {
            best = best.max(temp(-0.05 + 0.06 * i as f64 / n as f64));
        }
        let got = s.thermal_cycle(d_mm).unwrap().peak_temp_c;
        assert!(
            ((got - best) / best).abs() < 0.005,
            "heat {heat} d {d_mm}: peak {got} vs scan {best}"
        );
    }
}
