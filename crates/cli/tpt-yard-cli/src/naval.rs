//! Naval-architecture commands over the prismatic hull model: `trim`,
//! `damage`, `scantling` and `girder`. They surface what the hydrostatics
//! library already computes; the prismatic screening caveats apply (see the
//! intact-stability and damage-stability book chapters).

use tpt_yard_core::json::Value;
use tpt_yard_hydrostatics::{
    high_strength_factor, local_plate_scantling, DamageCompartment, HullForm,
    LocalPlateScantlingInput, RuleTable, WeightItem,
};

use crate::args::{CliError, Parsed, CHECK_PREFIX};

fn num_json(n: f64) -> Value {
    Value::Number(n)
}

fn obj(pairs: Vec<(&str, Value)>) -> Value {
    Value::Object(pairs.into_iter().map(|(k, v)| (k.to_string(), v)).collect())
}

/// A required numeric flag.
fn need(p: &Parsed, flag: &str) -> Result<f64, CliError> {
    p.positive(flag)?
        .ok_or_else(|| CliError::Usage(format!("--{flag} is required")))
}

/// The prismatic hull from `--loa --boa --cb [--cwp]`.
fn hull_from_flags(p: &Parsed) -> Result<HullForm, CliError> {
    let cb = need(p, "cb")?;
    let cwp = p.positive("cwp")?.unwrap_or(0.85);
    if cb > 1.0 || cwp > 1.0 {
        return Err(CliError::Usage(
            "--cb and --cwp are fractions in (0, 1]".into(),
        ));
    }
    Ok(HullForm {
        loa_m: need(p, "loa")?,
        boa_m: need(p, "boa")?,
        cb,
        cwp,
    })
}

/// `trim`: the even-keel-plus-trim equilibrium for a displacement and LCG.
pub fn trim(p: &Parsed, json_mode: bool) -> Result<(), CliError> {
    let hull = hull_from_flags(p)?;
    let disp = need(p, "displacement")?;
    let lcg = p.number("lcg")?.unwrap_or(0.0);
    let kg = p.number("kg")?;
    let r = hull.trim_equilibrium(disp, lcg, kg).ok_or_else(|| {
        CliError::Failed("no trim equilibrium: the LCG is beyond what the hull can balance".into())
    })?;
    if json_mode {
        let mut f = vec![
            ("mean_draft_m", num_json(r.mean_draft_m)),
            ("fore_draft_m", num_json(r.fore_draft_m)),
            ("aft_draft_m", num_json(r.aft_draft_m)),
            ("trim_m", num_json(r.trim_m)),
            ("trim_angle_deg", num_json(r.trim_angle_deg)),
            ("lcb_m", num_json(r.lcb_m)),
            ("displacement_t", num_json(r.displacement_t)),
        ];
        if let Some(gm) = r.gm_m {
            f.push(("gm_m", num_json(gm)));
        }
        println!("{}", obj(f).to_string_compact());
    } else {
        println!("Trim equilibrium (prismatic model)");
        println!(
            "  mean draft {:.3} m  (fore {:.3} / aft {:.3})",
            r.mean_draft_m, r.fore_draft_m, r.aft_draft_m
        );
        println!(
            "  trim {:.3} m by the bow ({:.3} deg), LCB {:.3} m from midship",
            r.trim_m, r.trim_angle_deg, r.lcb_m
        );
        if let Some(gm) = r.gm_m {
            println!("  GM {gm:.3} m at the mean draft");
        }
    }
    Ok(())
}

fn field(v: &Value, key: &str, ctx: &str) -> Result<f64, String> {
    v.get(key)
        .and_then(Value::as_f64)
        .filter(|n| n.is_finite())
        .ok_or_else(|| format!("{CHECK_PREFIX}{ctx}: '{key}' missing or not a number"))
}

/// `damage CASE.json`: the added-weight damage screen, survival inputs and
/// optional flooding stages.
pub fn damage(p: &Parsed, json_mode: bool) -> Result<(), CliError> {
    let path = p.pos(0).unwrap_or_default();
    let text = std::fs::read_to_string(path).map_err(|e| format!("reading {path}: {e}"))?;
    let v = Value::parse(&text).map_err(|e| format!("{CHECK_PREFIX}{path}: {e}"))?;
    let h = v
        .get("hull")
        .ok_or_else(|| format!("{CHECK_PREFIX}{path}: 'hull' missing"))?;
    let hull = HullForm {
        loa_m: field(h, "loa_m", path)?,
        boa_m: field(h, "boa_m", path)?,
        cb: field(h, "cb", path)?,
        cwp: h.get("cwp").and_then(Value::as_f64).unwrap_or(0.85),
    };
    let depth = h.get("depth_m").and_then(Value::as_f64);
    let l = v
        .get("loading")
        .ok_or_else(|| format!("{CHECK_PREFIX}{path}: 'loading' missing"))?;
    let (disp, lcg, kg) = (
        field(l, "displacement_t", path)?,
        l.get("lcg_m").and_then(Value::as_f64).unwrap_or(0.0),
        field(l, "kg_m", path)?,
    );
    let fsm = l
        .get("free_surface_moment_tm")
        .and_then(Value::as_f64)
        .unwrap_or(0.0);
    let comps_v = v
        .get("compartments")
        .and_then(Value::as_array)
        .ok_or_else(|| format!("{CHECK_PREFIX}{path}: 'compartments' must be an array"))?;
    let mut comps = Vec::new();
    for (i, c) in comps_v.iter().enumerate() {
        let ctx = format!("{path} compartments[{i}]");
        comps.push(DamageCompartment {
            name: c
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or("compartment")
                .to_string(),
            volume_m3: field(c, "volume_m3", &ctx)?,
            centroid: (
                c.get("x_m").and_then(Value::as_f64).unwrap_or(0.0),
                c.get("y_m").and_then(Value::as_f64).unwrap_or(0.0),
                field(c, "z_m", &ctx)?,
            ),
            free_surface_moment_tm: c
                .get("free_surface_moment_tm")
                .and_then(Value::as_f64)
                .unwrap_or(0.0),
        });
    }
    let flooding = p
        .number("flooding-deg")?
        .or_else(|| v.get("flooding_angle_deg").and_then(Value::as_f64));
    let stages = p.count("stages", 1, 100)?;

    let r = match depth {
        Some(d) => hull.damage_stability_with_depth(disp, lcg, kg, fsm, &comps, d),
        None => hull.damage_stability(disp, lcg, kg, fsm, &comps),
    }
    .ok_or_else(|| CliError::Failed("the damaged equilibrium could not be solved".into()))?;
    let surv = hull
        .damaged_survivability_cargo_with_flooding(disp, lcg, kg, fsm, &comps, flooding)
        .map_err(|e| CliError::Failed(e.to_string()))?;
    let staged = match stages {
        Some(n) => Some(
            hull.damage_stages_with_flooding(disp, lcg, kg, fsm, &comps, n as u32, flooding)
                .map_err(|e| CliError::Failed(e.to_string()))?,
        ),
        None => None,
    };
    if json_mode {
        let mut f = vec![
            ("displacement_t", num_json(r.displacement_t)),
            ("flooding_mass_t", num_json(r.flooding_mass_t)),
            ("mean_draft_m", num_json(r.mean_draft_m)),
            ("trim_m", num_json(r.trim_m)),
            ("list_angle_deg", num_json(r.list_angle_deg)),
            ("gm_m", num_json(r.gm_m)),
            (
                "passes_one_compartment",
                Value::Bool(r.passes_one_compartment),
            ),
            ("gz_max_m", num_json(surv.gz_max_m)),
            ("range_deg", num_json(surv.range_deg)),
            ("s_factor", num_json(surv.s_factor)),
            (
                "notes",
                Value::Array(r.notes.iter().cloned().map(Value::String).collect()),
            ),
        ];
        if let Some(st) = &staged {
            f.push((
                "stages",
                Value::Array(
                    st.iter()
                        .map(|s| {
                            obj(vec![
                                ("fraction", num_json(s.fraction)),
                                ("mean_draft_m", num_json(s.mean_draft_m)),
                                ("heel_deg", num_json(s.heel_deg)),
                                ("gm_m", num_json(s.gm_m)),
                                ("gz_max_m", num_json(s.gz_max_m)),
                                ("range_deg", num_json(s.range_deg)),
                            ])
                        })
                        .collect(),
                ),
            ));
        }
        println!("{}", obj(f).to_string_compact());
    } else {
        println!("Damage screen (added-weight method, prismatic model)");
        println!(
            "  flooded {:.0} t -> displacement {:.0} t, mean draft {:.2} m, trim {:.2} m",
            r.flooding_mass_t, r.displacement_t, r.mean_draft_m, r.trim_m
        );
        println!(
            "  list {:.2} deg, damaged GM {:.3} m: {}",
            r.list_angle_deg,
            r.gm_m,
            if r.passes_one_compartment {
                "meets the 0.05 m floor"
            } else {
                "FAILS the 0.05 m floor"
            }
        );
        println!(
            "  survival inputs: GZmax {:.3} m, range {:.1} deg, s = {:.3}{}",
            surv.gz_max_m,
            surv.range_deg,
            surv.s_factor,
            if flooding.is_none() {
                " (no downflooding angle: upper bound)"
            } else {
                ""
            }
        );
        for n in &r.notes {
            println!("  - {n}");
        }
        if let Some(st) = &staged {
            println!("  stage  fraction  draft(m)  heel(deg)  GM(m)  GZmax(m)  range(deg)");
            for (i, s) in st.iter().enumerate() {
                println!(
                    "  {:>5}  {:>8.2}  {:>8.2}  {:>9.2}  {:>5.2}  {:>8.3}  {:>10.1}",
                    i + 1,
                    s.fraction,
                    s.mean_draft_m,
                    s.heel_deg,
                    s.gm_m,
                    s.gz_max_m,
                    s.range_deg
                );
            }
        }
    }
    if !r.passes_one_compartment {
        return Err(CliError::Check(format!(
            "the damaged GM {:.3} m is below the 0.05 m floor",
            r.gm_m
        )));
    }
    Ok(())
}

/// `scantling`: required plate thickness, optionally against a rule table.
pub fn scantling(p: &Parsed, json_mode: bool) -> Result<(), CliError> {
    let k = match p.value("grade") {
        Some(g) => high_strength_factor(g).ok_or_else(|| {
            CliError::Usage(format!(
                "unknown steel grade '{g}' (MS, AH32/36/40, DH.., EH..)"
            ))
        })?,
        None => 1.0,
    };
    let corrosion = p.number("corrosion")?.unwrap_or(0.0);
    if corrosion < 0.0 {
        return Err(CliError::Usage("--corrosion cannot be negative".into()));
    }
    let input = LocalPlateScantlingInput {
        spacing_m: need(p, "spacing")?,
        long_span_m: p.positive("long-span")?,
        pressure_kn_m2: p
            .number("pressure")?
            .ok_or_else(|| CliError::Usage("--pressure is required".into()))?,
        allowable_bending_mpa: need(p, "allowable")?,
        material_factor_k: k,
        boundary_factor: p.positive("boundary")?.unwrap_or(1.0),
        corrosion_addition_mm: corrosion,
        applied_compression_mpa: p.number("compression")?,
        youngs_modulus_gpa: p.positive("youngs")?.unwrap_or(206.0),
    };
    let r = local_plate_scantling(input).map_err(|e| CliError::Usage(e.to_string()))?;
    let rule = match (p.value("rules"), p.value("member")) {
        (Some(file), Some(member)) => {
            let length = need(p, "length")?;
            let text = std::fs::read_to_string(file).map_err(|e| format!("reading {file}: {e}"))?;
            let table = RuleTable::from_json_str(&text)
                .map_err(|e| format!("{CHECK_PREFIX}{file}: {e}"))?;
            Some(
                table
                    .check_plate(member, length, &r)
                    .map_err(|e| CliError::Usage(e.to_string()))?,
            )
        }
        (None, None) => None,
        _ => {
            return Err(CliError::Usage(
                "--rules and --member go together (and need --length)".into(),
            ))
        }
    };
    if json_mode {
        let mut f = vec![
            ("bending_net_mm", num_json(r.bending_net_mm)),
            ("governing_net_mm", num_json(r.governing_net_mm)),
            ("with_corrosion_mm", num_json(r.with_corrosion_mm)),
        ];
        if let Some(b) = r.buckling_net_mm {
            f.push(("buckling_net_mm", num_json(b)));
        }
        if let Some(c) = &rule {
            f.push(("rule_minimum_gross_mm", num_json(c.rule_minimum_gross_mm)));
            f.push(("required_gross_mm", num_json(c.required_gross_mm)));
        }
        println!("{}", obj(f).to_string_compact());
    } else {
        println!("Plate scantling (clamped slab + Euler buckling, screening)");
        println!(
            "  bending {:.2} mm net{}",
            r.bending_net_mm,
            r.buckling_net_mm
                .map_or(String::new(), |b| format!(", buckling {b:.2} mm net"))
        );
        println!(
            "  governing {:.2} mm net, {:.2} mm with {corrosion} mm corrosion addition",
            r.governing_net_mm, r.with_corrosion_mm
        );
        if let Some(c) = &rule {
            println!(
                "  rule minimum {:.2} mm gross -> required {:.2} mm ({})",
                c.rule_minimum_gross_mm,
                c.required_gross_mm,
                match c.governed_by {
                    tpt_yard_hydrostatics::RuleGoverned::RuleMinimum => "set by the rule minimum",
                    tpt_yard_hydrostatics::RuleGoverned::Calculation => "set by the calculation",
                }
            );
        }
    }
    Ok(())
}

/// `girder WEIGHTS.csv`: still-water bending moment of lumped weights on
/// uniform buoyancy, against a limit, plus the required section modulus.
pub fn girder(p: &Parsed, json_mode: bool) -> Result<(), CliError> {
    let hull = hull_from_flags(p)?;
    let path = p.pos(0).unwrap_or_default();
    let text = std::fs::read_to_string(path).map_err(|e| format!("reading {path}: {e}"))?;
    let mut items = Vec::new();
    for (i, line) in text.lines().enumerate() {
        let line = line.split('#').next().unwrap_or("").trim();
        if line.is_empty() {
            continue;
        }
        let cells: Vec<&str> = line.split(',').map(str::trim).collect();
        let nums: Vec<Option<f64>> = cells
            .iter()
            .map(|c| c.parse::<f64>().ok().filter(|n| n.is_finite()))
            .collect();
        if nums.iter().all(Option::is_none) && items.is_empty() {
            continue; // header
        }
        match (cells.len(), nums.as_slice()) {
            (2, [Some(x), Some(m)]) => items.push(WeightItem {
                x_m: *x,
                mass_t: *m,
            }),
            _ => {
                return Err(CliError::Check(format!(
                    "{path}: line {}: expected x_m,mass_t",
                    i + 1
                )))
            }
        }
    }
    if items.is_empty() {
        return Err(CliError::Check(format!("{path}: no weight rows")));
    }
    let stations = p.count("stations", 4, 2000)?.unwrap_or(100) as usize;
    let r = match p.positive("limit")? {
        Some(limit) => hull.hull_girder_strength_with_limit(&items, stations, limit),
        None => hull.hull_girder_strength(&items, stations),
    };
    let k = match p.value("grade") {
        Some(g) => Some(
            high_strength_factor(g)
                .ok_or_else(|| CliError::Usage(format!("unknown steel grade '{g}'")))?,
        ),
        None => None,
    };
    let modulus = k.and_then(|k| hull.scantling_requirement_tm(r.peak_swbm_tm, k));
    if json_mode {
        let mut f = vec![
            ("peak_swbm_tm", num_json(r.peak_swbm_tm)),
            ("peak_swbm_knm", num_json(r.peak_swbm_knm())),
            ("allowable_tm", num_json(r.allowable_tm)),
            ("utilization", num_json(r.utilization)),
            ("passed", Value::Bool(r.passed)),
            ("peak_sign", num_json(r.peak_sign)),
        ];
        if let Some(m) = &modulus {
            f.push(("required_modulus_m3", num_json(m.required_modulus_m3)));
        }
        println!("{}", obj(f).to_string_compact());
    } else {
        println!("Still-water bending moment (uniform buoyancy, lumped weights)");
        println!(
            "  peak {:.0} t.m ({:.0} kN.m), {} at station {}",
            r.peak_swbm_tm,
            r.peak_swbm_knm(),
            if r.peak_sign > 0.0 {
                "sagging"
            } else {
                "hogging"
            },
            r.peak_station
        );
        println!(
            "  allowable {:.0} t.m{} -> utilisation {:.2}: {}",
            r.allowable_tm,
            if p.value("limit").is_some() {
                ""
            } else {
                " (screening proxy, not a class limit: pass --limit from the loading manual)"
            },
            r.utilization,
            if r.passed { "within" } else { "EXCEEDS" }
        );
        if let Some(m) = &modulus {
            println!(
                "  required section modulus {:.2} m3 (rule wave moment included)",
                m.required_modulus_m3
            );
        }
    }
    if !r.passed {
        return Err(CliError::Check(
            "the still-water bending moment exceeds the allowable".into(),
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    #[test]
    fn json_helpers_build_objects() {
        let v = super::obj(vec![("a", super::num_json(1.0))]);
        assert_eq!(v.to_string_compact(), "{\"a\":1}");
    }
}
