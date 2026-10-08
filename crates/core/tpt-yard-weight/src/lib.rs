//! Weight and centre-of-gravity management for vessels under construction.
//!
//! A [`WeightModel`] is the single source of truth for mass properties. Every
//! measurable mass on the vessel is a [`WeightItem`] with a status
//! ([`ItemStatus`]) that advances as procurement and installation proceed.
//! The model answers the two questions a shipyard asks continuously: *how
//! much does it weigh now* ([`WeightModel::total_weight`]) and *where is the
//! centre of gravity* ([`WeightModel::centre_of_gravity`]).
//!
//! # Semantics
//!
//! - [`WeightModel::total_weight`] follows the master-plan convention: items
//!   that are [`ItemStatus::Installed`] count at their **as-built** weight,
//!   everything still in play (`Design`, `Ordered`, `Received`) counts at its
//!   **predicted** weight — i.e. the current best estimate of the lightship
//!   weight.
//! - [`WeightModel::installed_weight`] counts only what is physically in the
//!   ship (as-built weight to date).
//! - [`WeightModel::weight_deviation`] compares the best estimate against the
//!   contractual [`WeightModel::design_weight_kg`].
//!
//! # Example
//!
//! ```
//! use tpt_yard_core::{ItemId, Vector3};
//! use tpt_yard_weight::{ItemStatus, WeightItem, WeightModel};
//!
//! let mut model = WeightModel::new(10_000.0, Vector3::new(60.0, 0.0, 6.0));
//! model.add_item(WeightItem {
//!     id: ItemId(1),
//!     name: "Block 211".into(),
//!     group: "hull".into(),
//!     weight_kg: 120.0,
//!     cog: Vector3::new(10.0, 0.0, 5.0),
//!     status: ItemStatus::Installed,
//!     margin_pct: 2.0,
//!     installed_by: None,
//! }).expect("valid weight item");
//! assert_eq!(model.installed_weight(), 120.0);
//! ```

use tpt_yard_core::{ItemId, MassProperties, Vector3};

/// Procurement / installation status of a weight item.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ItemStatus {
    /// Predicted in design; not yet ordered.
    Design,
    /// Ordered from the supplier.
    Ordered,
    /// Delivered to the yard, not yet installed.
    Received,
    /// Physically installed in the vessel (as-built weight is now known).
    Installed,
    /// Installed and later swapped out (kept for history, not counted).
    Replaced,
}

impl ItemStatus {
    /// True if the item is physically in the vessel.
    pub fn is_installed(self) -> bool {
        matches!(self, ItemStatus::Installed)
    }
}

/// One measurable mass on the vessel.
#[derive(Debug, Clone, PartialEq)]
pub struct WeightItem {
    /// Item identifier.
    pub id: ItemId,
    /// Item name.
    pub name: String,
    /// Grouping key for reports: system or zone (e.g. "hull", "machinery",
    /// "zone 3"). Choose one convention per model.
    pub group: String,
    /// Mass, kg. For `Installed` items this is the *as-built* (weighed or
    /// updated) mass; otherwise the predicted mass.
    pub weight_kg: f64,
    /// Centre of gravity, m, in the ship coordinate system.
    pub cog: Vector3,
    /// Current lifecycle status.
    pub status: ItemStatus,
    /// Growth margin held on this item, percent of `weight_kg`.
    pub margin_pct: f64,
    /// The assembly activity that installs this item, if tracked. The digital
    /// twin flips `status` to [`ItemStatus::Installed`] when that activity
    /// completes.
    pub installed_by: Option<tpt_yard_assembly::ActivityId>,
}

impl WeightItem {
    /// Effective mass including the growth margin, kg.
    pub fn weight_with_margin_kg(&self) -> f64 {
        self.weight_kg * (1.0 + self.margin_pct / 100.0)
    }
}

/// Aggregated weight report.
#[derive(Debug, Clone, PartialEq)]
pub struct WeightReport {
    /// Current best-estimate total (installed + predicted remainder), kg.
    pub total_weight_kg: f64,
    /// Physically installed weight, kg.
    pub installed_weight_kg: f64,
    /// Contractual design weight, kg.
    pub design_weight_kg: f64,
    /// `total_weight_kg - design_weight_kg`; positive means overweight.
    pub deviation_kg: f64,
    /// Total held margin, kg.
    pub margin_kg: f64,
    /// Centre of gravity of the best-estimate total, m.
    pub cog: Vector3,
    /// Count of items still not installed.
    pub outstanding_items: usize,
    /// Weight by group key (system or zone), kg, descending.
    pub by_group: Vec<(String, f64)>,
    /// Best estimate including growth margins, kg.
    pub best_estimate_with_margin_kg: f64,
    /// The contractual design CoG, m (the report CoG is the current
    /// best estimate; the two together show the drift).
    pub design_cog: Vector3,
}

/// Errors returned by weight-model operations.
#[derive(Debug, Clone, PartialEq)]
pub enum WeightError {
    /// The referenced item does not exist.
    UnknownItem(ItemId),
    /// The model holds no countable mass, so a CoG cannot be defined.
    EmptyModel,
    /// An item with this id is already in the model.
    DuplicateItem(ItemId),
    /// A weight must be finite and non-negative (as-built updates
    /// especially: a NaN or negative measurement is instrument error).
    InvalidWeight(f64),
    /// An item's centre of gravity has a NaN or infinite component.
    InvalidCog(Vector3),
    /// An item's growth margin is NaN or infinite.
    InvalidMargin(f64),
}

/// True when `x` is finite and strictly positive (NaN and +/-inf fail,
/// which a naive `x <= 0.0` guard would let through).
fn finite_positive(x: f64) -> bool {
    x.is_finite() && x > 0.0
}

impl std::fmt::Display for WeightError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            WeightError::UnknownItem(id) => write!(f, "unknown weight item {id}"),
            WeightError::EmptyModel => {
                write!(f, "no countable items: centre of gravity undefined")
            }
            WeightError::DuplicateItem(id) => write!(f, "duplicate weight item {id}"),
            WeightError::InvalidWeight(w) => {
                write!(f, "invalid weight {w} (must be finite and >= 0)")
            }
            WeightError::InvalidCog(c) => {
                write!(
                    f,
                    "invalid centre of gravity ({}, {}, {}): must be finite",
                    c.x, c.y, c.z
                )
            }
            WeightError::InvalidMargin(m) => {
                write!(f, "invalid margin {m} (must be finite)")
            }
        }
    }
}

impl std::error::Error for WeightError {}

/// The weight model: all items plus the contractual design target.
#[derive(Debug, Clone, PartialEq)]
pub struct WeightModel {
    /// Contractual design (lightship) weight, kg.
    pub design_weight_kg: f64,
    /// Contractual design centre of gravity, m.
    pub design_cog: Vector3,
    /// All tracked items.
    pub items: Vec<WeightItem>,
}

/// Outcome of [`WeightModel::monte_carlo_risk`]: the sampled weight and
/// CoG distribution against the design.
#[derive(Debug, Clone, PartialEq)]
pub struct WeightRisk {
    /// Number of Monte Carlo samples actually run.
    pub samples: u32,
    /// Median of the sampled total weight, kg.
    pub p50_weight_kg: f64,
    /// 90th percentile of the sampled total weight, kg (the growth risk
    /// figure a design review cares about).
    pub p90_weight_kg: f64,
    /// Mean of the sampled total weight, kg.
    pub mean_weight_kg: f64,
    /// Median CoG displacement from the nominal CoG, m.
    pub p50_cog_shift_m: f64,
    /// 90th percentile CoG displacement from the nominal CoG, m.
    pub p90_cog_shift_m: f64,
    /// The design (declared) total weight, kg, for reference.
    pub design_weight_kg: f64,
}

/// Seedable XOR/shift RNG (deterministic across runs and platforms —
/// review requirement: reproducible planning outputs).
struct XorShift(u64);

impl XorShift {
    fn next_f64(&mut self) -> f64 {
        let mut x = self.0;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.0 = x;
        (x.wrapping_mul(0x2545F4914F6CDD1D) >> 11) as f64 / (1u64 << 53) as f64
    }

    /// Triangular sample on [min, mode, max] by inverse CDF.
    fn triangular(&mut self, min: f64, mode: f64, max: f64) -> f64 {
        let r = self.next_f64();
        let f = (mode - min) / (max - min).max(1e-12);
        if min >= max {
            return mode;
        }
        if r < f {
            min + (r * (max - min) * (mode - min)).sqrt()
        } else {
            max - ((1.0 - r) * (max - min) * (max - mode)).sqrt()
        }
    }
}

impl WeightModel {
    /// Creates an empty model with the contractual design target.
    pub fn new(design_weight_kg: f64, design_cog: Vector3) -> Self {
        Self {
            design_weight_kg,
            design_cog,
            items: Vec::new(),
        }
    }

    /// Adds an item to the model.
    ///
    /// # Errors
    ///
    /// [`WeightError::DuplicateItem`] if an item with this id is already
    /// present (a silent duplicate would double-count the mass), and
    /// [`WeightError::InvalidWeight`] on a NaN or negative weight.
    pub fn add_item(&mut self, item: WeightItem) -> Result<(), WeightError> {
        if !item.weight_kg.is_finite() || item.weight_kg < 0.0 {
            return Err(WeightError::InvalidWeight(item.weight_kg));
        }
        if !(item.cog.x.is_finite() && item.cog.y.is_finite() && item.cog.z.is_finite()) {
            return Err(WeightError::InvalidCog(item.cog));
        }
        if !item.margin_pct.is_finite() {
            return Err(WeightError::InvalidMargin(item.margin_pct));
        }
        if self.items.iter().any(|i| i.id == item.id) {
            return Err(WeightError::DuplicateItem(item.id));
        }
        self.items.push(item);
        Ok(())
    }

    /// Marks an item installed; the as-built weight becomes authoritative.
    ///
    /// # Errors
    ///
    /// [`WeightError::UnknownItem`] if the id is not in the model.
    pub fn mark_installed(&mut self, id: ItemId, as_built_kg: f64) -> Result<(), WeightError> {
        if !as_built_kg.is_finite() || as_built_kg < 0.0 {
            return Err(WeightError::InvalidWeight(as_built_kg));
        }
        let item = self
            .items
            .iter_mut()
            .find(|i| i.id == id)
            .ok_or(WeightError::UnknownItem(id))?;
        item.status = ItemStatus::Installed;
        item.weight_kg = as_built_kg;
        Ok(())
    }

    /// Items with a given status.
    pub fn items_with_status(&self, status: ItemStatus) -> impl Iterator<Item = &WeightItem> {
        self.items.iter().filter(move |i| i.status == status)
    }

    /// Current best-estimate weight, kg: installed items at as-built mass,
    /// all other non-replaced items at predicted mass.
    pub fn total_weight(&self) -> f64 {
        self.items
            .iter()
            .filter(|i| !matches!(i.status, ItemStatus::Replaced))
            .map(|i| i.weight_kg)
            .sum()
    }

    /// Weight physically installed to date, kg.
    pub fn installed_weight(&self) -> f64 {
        self.items
            .iter()
            .filter(|i| i.status.is_installed())
            .map(|i| i.weight_kg)
            .sum()
    }

    /// Centre of gravity of the current best-estimate set, m.
    ///
    /// # Errors
    ///
    /// [`WeightError::EmptyModel`] when nothing countable is present.
    pub fn centre_of_gravity(&self) -> Result<Vector3, WeightError> {
        let mut moment = Vector3::ZERO;
        let mut total = 0.0;
        for i in &self.items {
            if matches!(i.status, ItemStatus::Replaced) {
                continue;
            }
            moment = moment + i.cog * i.weight_kg;
            total += i.weight_kg;
        }
        if !finite_positive(total) {
            return Err(WeightError::EmptyModel);
        }
        Ok(moment / total)
    }

    /// Centre of gravity of the installed subset only (as-built CoG), m.
    ///
    /// # Errors
    ///
    /// [`WeightError::EmptyModel`] if nothing is installed yet.
    pub fn installed_centre_of_gravity(&self) -> Result<Vector3, WeightError> {
        let mut moment = Vector3::ZERO;
        let mut total = 0.0;
        for i in self.items.iter().filter(|i| i.status.is_installed()) {
            moment = moment + i.cog * i.weight_kg;
            total += i.weight_kg;
        }
        if !finite_positive(total) {
            return Err(WeightError::EmptyModel);
        }
        Ok(moment / total)
    }

    /// Mass properties of the current best-estimate set.
    pub fn mass_properties(&self) -> MassProperties {
        MassProperties {
            mass_kg: self.total_weight(),
            cog: self.centre_of_gravity().unwrap_or(Vector3::ZERO),
        }
    }

    /// Best-estimate total minus the contractual design weight, kg (positive
    /// = overweight).
    pub fn weight_deviation(&self) -> f64 {
        self.total_weight() - self.design_weight_kg
    }

    /// Best-estimate weight including every item's growth margin, kg.
    pub fn total_with_margin_kg(&self) -> f64 {
        self.items
            .iter()
            .filter(|i| !matches!(i.status, ItemStatus::Replaced))
            .map(|i| i.weight_with_margin_kg())
            .sum()
    }

    /// Monte Carlo weight risk (review 7H leftover: "weight-risk roll-up").
    ///
    /// Each countable item's weight is sampled from a triangular
    /// distribution at `weight · (1 ± uncertainty_frac)` around the
    /// nominal; per sample the total and CoG of the non-`Replaced` items
    /// are rolled up (the same rule as [`Self::total_weight`] and
    /// [`Self::centre_of_gravity`]). Seed-deterministic: the same seed
    /// reproduces the same percentiles.
    ///
    /// The triangular mean equals the nominal, so `mean_weight_kg`
    /// approximates the nominal total while `p90_weight_kg` sits above it
    /// — the growth risk a design review provisions for.
    ///
    /// # Errors
    ///
    /// [`WeightError::EmptyModel`] when no countable item exists, and
    /// [`WeightError::InvalidWeight`] for a negative or non-finite
    /// `uncertainty_frac`.
    pub fn monte_carlo_risk(
        &self,
        uncertainty_frac: f64,
        n_samples: u32,
        seed: u64,
    ) -> Result<WeightRisk, WeightError> {
        if !uncertainty_frac.is_finite() || uncertainty_frac < 0.0 {
            return Err(WeightError::InvalidWeight(uncertainty_frac));
        }
        let countable: Vec<&WeightItem> = self
            .items
            .iter()
            .filter(|i| !matches!(i.status, ItemStatus::Replaced))
            .collect();
        if countable.is_empty() {
            return Err(WeightError::EmptyModel);
        }
        let u = uncertainty_frac.clamp(0.0, 10.0);
        let n = n_samples.max(1);
        let mut rng = XorShift(if seed == 0 { 0x853c49e6748fea9b } else { seed });
        let nominal_cog = self.centre_of_gravity()?;

        let mut totals = Vec::with_capacity(n as usize);
        let mut shifts = Vec::with_capacity(n as usize);
        for _ in 0..n {
            let mut moment = Vector3::ZERO;
            let mut total = 0.0;
            for item in &countable {
                let w = rng.triangular(
                    item.weight_kg * (1.0 - u),
                    item.weight_kg,
                    item.weight_kg * (1.0 + u),
                );
                moment = moment + item.cog * w;
                total += w;
            }
            let cog = moment / total;
            shifts.push((cog - nominal_cog).length());
            totals.push(total);
        }

        totals.sort_by(f64::total_cmp);
        shifts.sort_by(f64::total_cmp);
        let p = |q: f64, v: &mut Vec<f64>| -> f64 {
            let idx = ((q * (v.len() as f64 - 1.0)).round()) as usize;
            v[idx.min(v.len() - 1)]
        };
        let mean = totals.iter().sum::<f64>() / totals.len() as f64;
        Ok(WeightRisk {
            samples: n,
            p50_weight_kg: p(0.50, &mut totals),
            p90_weight_kg: p(0.90, &mut totals),
            mean_weight_kg: mean,
            p50_cog_shift_m: p(0.50, &mut shifts),
            p90_cog_shift_m: p(0.90, &mut shifts),
            design_weight_kg: self.design_weight_kg,
        })
    }

    /// Sum of margins over countable items, kg.
    pub fn total_margin_kg(&self) -> f64 {
        self.items
            .iter()
            .filter(|i| !matches!(i.status, ItemStatus::Replaced))
            .map(|i| i.weight_kg * i.margin_pct / 100.0)
            .sum()
    }

    /// Serializes the model to JSON: `{"design_weight_kg":...,
    /// "design_cog":[x,y,z],"items":[...]}`. Items keep id, name, group,
    /// weight, cog, status name, margin and the `installed_by` activity so
    /// a twin can pause and resume (review 7C persistence item).
    pub fn to_json(&self) -> tpt_yard_core::json::Value {
        use tpt_yard_core::json::Value;
        let status_name = |st: &ItemStatus| match st {
            ItemStatus::Design => "Design",
            ItemStatus::Ordered => "Ordered",
            ItemStatus::Received => "Received",
            ItemStatus::Installed => "Installed",
            ItemStatus::Replaced => "Replaced",
        };
        let items = self
            .items
            .iter()
            .map(|i| {
                Value::Object(vec![
                    ("id".into(), Value::Number(i.id.0 as f64)),
                    ("name".into(), Value::String(i.name.clone())),
                    ("group".into(), Value::String(i.group.clone())),
                    ("weight_kg".into(), Value::Number(i.weight_kg)),
                    (
                        "cog".into(),
                        Value::Array(vec![
                            Value::Number(i.cog.x),
                            Value::Number(i.cog.y),
                            Value::Number(i.cog.z),
                        ]),
                    ),
                    (
                        "status".into(),
                        Value::String(status_name(&i.status).into()),
                    ),
                    ("margin_pct".into(), Value::Number(i.margin_pct)),
                    (
                        "installed_by".into(),
                        match i.installed_by {
                            Some(a) => Value::Number(a.0 as f64),
                            None => Value::Null,
                        },
                    ),
                ])
            })
            .collect();
        Value::Object(vec![
            (
                "design_weight_kg".into(),
                Value::Number(self.design_weight_kg),
            ),
            (
                "design_cog".into(),
                Value::Array(vec![
                    Value::Number(self.design_cog.x),
                    Value::Number(self.design_cog.y),
                    Value::Number(self.design_cog.z),
                ]),
            ),
            ("items".into(), Value::Array(items)),
        ])
    }

    /// Restores a model written by [`WeightModel::to_json`].
    ///
    /// # Errors
    ///
    /// [`WeightError::DuplicateItem`] for repeated item ids,
    /// [`WeightError::InvalidWeight`] for malformed weights, and
    /// [`CoreError`] shape errors for a malformed document.
    pub fn from_json_value(
        v: &tpt_yard_core::json::Value,
    ) -> Result<Self, tpt_yard_core::CoreError> {
        use tpt_yard_core::json::Value;
        use tpt_yard_core::CoreError;
        let field = |k: &str| {
            v.get(k)
                .ok_or_else(|| CoreError::missing_field(format!("weight model: {k}")))
        };
        let num = |o: &Value, k: &str| -> Result<f64, CoreError> {
            o.get(k)
                .and_then(|n| n.as_f64())
                .ok_or_else(|| CoreError::type_error(format!("weight model: {k} must be a number")))
        };
        let vec3 = |o: &Value, k: &str| -> Result<Vector3, CoreError> {
            let a = o.get(k).and_then(|x| x.as_array()).ok_or_else(|| {
                CoreError::type_error(format!("weight model: {k} must be [x,y,z]"))
            })?;
            if a.len() != 3 {
                return Err(CoreError::type_error(format!(
                    "weight model: {k} must have 3 components"
                )));
            }
            let comp = |i: usize| -> Result<f64, CoreError> {
                a[i].as_f64()
                    .ok_or_else(|| {
                        CoreError::type_error(format!("weight model: {k}[{i}] must be a number"))
                    })
                    .and_then(|n| {
                        n.is_finite().then_some(n).ok_or_else(|| {
                            CoreError::type_error(format!("weight model: {k}[{i}] must be finite"))
                        })
                    })
            };
            Ok(Vector3::new(comp(0)?, comp(1)?, comp(2)?))
        };

        let design_weight_kg = num(v, "design_weight_kg")?;
        if !design_weight_kg.is_finite() || design_weight_kg < 0.0 {
            return Err(CoreError::type_error(
                "weight model: design_weight_kg must be finite and non-negative",
            ));
        }
        let design_cog = vec3(v, "design_cog")?;
        let mut model = WeightModel::new(design_weight_kg, design_cog);
        let items = field("items")?
            .as_array()
            .ok_or_else(|| CoreError::type_error("weight model: items must be an array"))?;
        for (idx, it) in items.iter().enumerate() {
            let bad =
                |msg: String| CoreError::type_error(format!("weight model: items[{idx}]: {msg}"));
            let status = match it
                .get("status")
                .ok_or_else(|| bad("missing 'status'".into()))?
                .as_str()
                .ok_or_else(|| bad("'status' must be a string".into()))?
            {
                "Design" => ItemStatus::Design,
                "Ordered" => ItemStatus::Ordered,
                "Received" => ItemStatus::Received,
                "Installed" => ItemStatus::Installed,
                "Replaced" => ItemStatus::Replaced,
                other => {
                    return Err(bad(format!("unknown item status '{other}'")));
                }
            };
            let id_v = it.get("id").ok_or_else(|| bad("missing 'id'".into()))?;
            let id = id_v
                .as_u64()
                .ok_or_else(|| bad("'id' must be a non-negative integer".into()))?;
            let item_name = it
                .get("name")
                .ok_or_else(|| bad("missing 'name'".into()))?
                .as_str()
                .ok_or_else(|| bad("'name' must be a string".into()))?;
            let group = it
                .get("group")
                .ok_or_else(|| bad("missing 'group'".into()))?
                .as_str()
                .ok_or_else(|| bad("'group' must be a string".into()))?;
            let margin_pct = it
                .get("margin_pct")
                .ok_or_else(|| bad("missing 'margin_pct'".into()))?
                .as_f64()
                .ok_or_else(|| bad("'margin_pct' must be a number".into()))?;
            if !margin_pct.is_finite() {
                return Err(bad("'margin_pct' must be finite".into()));
            }
            let installed_by = match it.get("installed_by") {
                None | Some(Value::Null) => None,
                Some(other) => {
                    let n = other
                        .as_u64()
                        .filter(|n| *n <= tpt_yard_core::MAX_JSON_ID)
                        .ok_or_else(|| {
                            bad("'installed_by' must be null or a non-negative integer".into())
                        })?;
                    Some(tpt_yard_assembly::ActivityId(n))
                }
            };
            model
                .add_item(WeightItem {
                    id: ItemId(id),
                    name: item_name.to_string(),
                    group: group.to_string(),
                    weight_kg: num(it, "weight_kg")?,
                    cog: vec3(it, "cog")?,
                    status,
                    margin_pct,
                    installed_by,
                })
                .map_err(|e| {
                    tpt_yard_core::CoreError::Validation(format!("weight model item: {e}"))
                })?;
        }
        Ok(model)
    }

    /// Aggregated report by group.
    pub fn weight_report(&self) -> WeightReport {
        let mut by_group: Vec<(String, f64)> = Vec::new();
        for i in &self.items {
            if matches!(i.status, ItemStatus::Replaced) {
                continue;
            }
            match by_group.iter_mut().find(|(g, _)| *g == i.group) {
                Some((_, w)) => *w += i.weight_kg,
                None => by_group.push((i.group.clone(), i.weight_kg)),
            }
        }
        by_group.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));
        WeightReport {
            total_weight_kg: self.total_weight(),
            installed_weight_kg: self.installed_weight(),
            design_weight_kg: self.design_weight_kg,
            deviation_kg: self.weight_deviation(),
            margin_kg: self.total_margin_kg(),
            best_estimate_with_margin_kg: self.total_with_margin_kg(),
            design_cog: self.design_cog,
            cog: self.centre_of_gravity().unwrap_or(Vector3::ZERO),
            outstanding_items: self
                .items
                .iter()
                .filter(|i| !i.status.is_installed() && !matches!(i.status, ItemStatus::Replaced))
                .count(),
            by_group,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn close(a: f64, b: f64, tol: f64) -> bool {
        (a - b).abs() < tol
    }

    use tpt_yard_assembly::ActivityId;

    /// Verification: sum of block weights must equal the vessel total.
    #[test]
    fn test_block_weight_sum() {
        let mut model = WeightModel::new(190_000.0, Vector3::new(70.0, 0.0, 7.0));
        // Ten blocks: 8 hull blocks of 15 t + 2 machinery blocks of 35 t.
        for b in 0..8u64 {
            model
                .add_item(WeightItem {
                    id: ItemId(b + 1),
                    name: format!("Hull block {b}"),
                    group: "hull".into(),
                    weight_kg: 15_000.0,
                    cog: Vector3::new(10.0 * b as f64, 0.0, 6.0),
                    status: ItemStatus::Installed,
                    margin_pct: 2.0,
                    installed_by: Some(ActivityId(b + 1)),
                })
                .expect("valid weight item");
        }
        for m in 0..2u64 {
            model
                .add_item(WeightItem {
                    id: ItemId(100 + m),
                    name: format!("Machinery block {m}"),
                    group: "machinery".into(),
                    weight_kg: 35_000.0,
                    cog: Vector3::new(20.0 + 30.0 * m as f64, 0.0, 4.0),
                    status: ItemStatus::Design,
                    margin_pct: 5.0,
                    installed_by: Some(ActivityId(50 + m)),
                })
                .expect("valid weight item");
        }
        let block_sum: f64 = model.items.iter().map(|i| i.weight_kg).sum();
        assert_eq!(model.total_weight(), block_sum);
        assert_eq!(model.total_weight(), 8.0 * 15_000.0 + 2.0 * 35_000.0);
        assert_eq!(model.installed_weight(), 8.0 * 15_000.0);
    }

    #[test]
    fn cog_is_weighted_mean() {
        let mut model = WeightModel::new(1.0, Vector3::ZERO);
        model
            .add_item(item(
                1,
                100.0,
                Vector3::new(0.0, 0.0, 0.0),
                ItemStatus::Installed,
            ))
            .expect("valid weight item");
        model
            .add_item(item(
                2,
                300.0,
                Vector3::new(4.0, 0.0, 0.0),
                ItemStatus::Installed,
            ))
            .expect("valid weight item");
        let cog = model.centre_of_gravity().unwrap();
        assert!((cog.x - 3.0).abs() < 1e-12);
        assert!(cog.y.abs() < 1e-12);
    }

    #[test]
    fn replaced_items_never_count() {
        let mut model = WeightModel::new(0.0, Vector3::ZERO);
        model
            .add_item(item(1, 100.0, Vector3::ZERO, ItemStatus::Installed))
            .expect("valid weight item");
        model
            .add_item(item(2, 50.0, Vector3::ZERO, ItemStatus::Replaced))
            .expect("valid weight item");
        assert_eq!(model.total_weight(), 100.0);
        model.items[1].status = ItemStatus::Design;
        assert_eq!(model.total_weight(), 150.0);
    }

    #[test]
    fn empty_model_has_no_cog() {
        let model = WeightModel::new(0.0, Vector3::ZERO);
        assert_eq!(model.centre_of_gravity(), Err(WeightError::EmptyModel));
    }

    #[test]
    fn deviation_and_report() {
        let mut model = WeightModel::new(1_000.0, Vector3::ZERO);
        let mut i1 = item(1, 600.0, Vector3::new(2.0, 0.0, 1.0), ItemStatus::Installed);
        i1.group = "installed".into();
        let mut i2 = item(2, 500.0, Vector3::new(-2.0, 0.0, 1.0), ItemStatus::Design);
        i2.group = "design".into();
        model.add_item(i1).expect("valid weight item");
        model.add_item(i2).expect("valid weight item");
        let report = model.weight_report();
        assert_eq!(report.total_weight_kg, 1_100.0);
        assert_eq!(report.deviation_kg, 100.0); // 100 kg overweight
        assert_eq!(report.installed_weight_kg, 600.0);
        assert_eq!(report.outstanding_items, 1);
        assert_eq!(report.by_group.len(), 2);
        assert_eq!(report.by_group[0].0, "installed"); // descending weight
        let cog = model.installed_centre_of_gravity().unwrap();
        assert!((cog.x - 2.0).abs() < 1e-12);
    }

    #[test]
    fn mark_installed_updates_weight() {
        let mut model = WeightModel::new(500.0, Vector3::ZERO);
        model
            .add_item(item(
                1,
                300.0,
                Vector3::new(1.0, 0.0, 0.0),
                ItemStatus::Received,
            ))
            .expect("valid weight item");
        model.mark_installed(ItemId(1), 315.0).unwrap();
        assert_eq!(model.installed_weight(), 315.0);
        assert_eq!(model.items[0].weight_kg, 315.0);
        assert!(matches!(
            model.mark_installed(ItemId(99), 1.0),
            Err(WeightError::UnknownItem(_))
        ));
    }

    #[test]
    fn margins_add_up() {
        let mut model = WeightModel::new(0.0, Vector3::ZERO);
        model
            .add_item(item(1, 100.0, Vector3::ZERO, ItemStatus::Design))
            .expect("valid weight item");
        model.items[0].margin_pct = 5.0;
        model
            .add_item(item(2, 200.0, Vector3::ZERO, ItemStatus::Design))
            .expect("valid weight item");
        model.items[1].margin_pct = 10.0;
        assert!((model.total_margin_kg() - 25.0).abs() < 1e-9);
        assert!((model.items[0].weight_with_margin_kg() - 105.0).abs() < 1e-9);
        // Regression (review 7B): margins must be reachable in a total.
        assert!((model.total_with_margin_kg() - 325.0).abs() < 1e-9);
    }

    /// Regression (review 7B): NaN or negative as-built measurements are
    /// instrument errors and must be rejected.
    #[test]
    fn invalid_weights_are_rejected() {
        let mut model = WeightModel::new(100.0, Vector3::ZERO);
        assert!(matches!(
            model.add_item(item(1, -5.0, Vector3::ZERO, ItemStatus::Design)),
            Err(WeightError::InvalidWeight(_))
        ));
        assert!(matches!(
            model.add_item(item(1, f64::NAN, Vector3::ZERO, ItemStatus::Design)),
            Err(WeightError::InvalidWeight(_))
        ));
        model
            .add_item(item(1, 100.0, Vector3::ZERO, ItemStatus::Design))
            .expect("valid weight item");
        assert!(matches!(
            model.mark_installed(ItemId(1), f64::NAN),
            Err(WeightError::InvalidWeight(_))
        ));
        assert!(matches!(
            model.mark_installed(ItemId(1), -1.0),
            Err(WeightError::InvalidWeight(_))
        ));
        assert_eq!(model.items[0].weight_kg, 100.0, "rejection must not mutate");
    }

    /// Regression (review 7C persistence): a model survives a JSON
    /// round-trip exactly.
    #[test]
    fn json_round_trip_preserves_the_model() {
        let mut model = WeightModel::new(190_000.0, Vector3::new(70.0, 0.0, 7.0));
        model
            .add_item(WeightItem {
                id: ItemId(1),
                name: "Block 211".into(),
                group: "hull".into(),
                weight_kg: 15_000.0,
                cog: Vector3::new(10.0, 0.0, 6.0),
                status: ItemStatus::Installed,
                margin_pct: 2.0,
                installed_by: Some(tpt_yard_assembly::ActivityId(5)),
            })
            .expect("valid weight item");
        model
            .add_item(WeightItem {
                id: ItemId(2),
                name: "Engine".into(),
                group: "machinery".into(),
                weight_kg: 42_000.0,
                cog: Vector3::new(30.0, 0.0, 4.0),
                status: ItemStatus::Ordered,
                margin_pct: 0.0,
                installed_by: None,
            })
            .expect("valid weight item");

        let json = model.to_json();
        let restored = WeightModel::from_json_value(&json).expect("restores");
        assert_eq!(restored, model);

        // The serialized form survives a text round-trip too.
        let text = json.to_string_compact();
        let v = tpt_yard_core::json::Value::parse(&text).expect("parses");
        assert_eq!(WeightModel::from_json_value(&v).unwrap(), model);

        // Malformed documents are rejected, not defaulted.
        assert!(
            WeightModel::from_json_value(&tpt_yard_core::json::Value::parse("{}").unwrap())
                .is_err()
        );
        assert!(
            WeightModel::from_json_value(
                &tpt_yard_core::json::Value::parse(
                    r#"{"design_weight_kg":1,"design_cog":[0,0,0],"items":[{"id":1,"weight_kg":-3,"cog":[0,0,0],"status":"Weird"}]}"#
                )
                .unwrap()
            )
            .is_err()
        );
    }

    /// Regression (review 7C): the loader must not silently default item
    /// fields or accept NaN coordinates (a NaN CoG used to slip through as
    /// a "number" placeholder and poisoned every downstream moment sum).
    #[test]
    fn json_loader_rejects_missing_or_malformed_item_fields() {
        let full = r#"{"design_weight_kg":100,"design_cog":[0,0,0],"items":[{"id":1,"name":"B","group":"hull","weight_kg":10,"cog":[1,2,3],"status":"Design","margin_pct":0,"installed_by":null}]}"#;
        assert!(
            WeightModel::from_json_value(&tpt_yard_core::json::Value::parse(full).unwrap()).is_ok()
        );

        let drop_field = |field: &str| {
            let text = full.replace(format!("\"{field}\":").as_str(), "\"_dropped\":");
            WeightModel::from_json_value(&tpt_yard_core::json::Value::parse(&text).unwrap())
        };
        for field in ["status", "name", "group", "margin_pct", "weight_kg", "cog"] {
            assert!(
                drop_field(field).is_err(),
                "missing '{field}' must be rejected"
            );
        }

        // A non-numeric CoG component must be an error, not NaN.
        let text = full.replace("[1,2,3]", "[1,\"x\",3]");
        assert!(
            WeightModel::from_json_value(&tpt_yard_core::json::Value::parse(&text).unwrap())
                .is_err()
        );

        // A fractional item id is not an id.
        let text = full.replace("\"id\":1,", "\"id\":1.5,");
        assert!(
            WeightModel::from_json_value(&tpt_yard_core::json::Value::parse(&text).unwrap())
                .is_err()
        );
    }

    /// Review 7H leftover: weight-risk Monte Carlo. The triangular mean
    /// equals the nominal, so with many samples the mean roll-up lands on
    /// the nominal total, the median sits at it, and the P90 is above —
    /// the growth-risk shape a design review provisions for.
    #[test]
    fn weight_risk_percentiles_are_sound() {
        let mut model = WeightModel::new(100_000.0, Vector3::new(50.0, 0.0, 8.0));
        for i in 0..10u64 {
            model
                .add_item(WeightItem {
                    id: ItemId(i + 1),
                    name: format!("block {i}"),
                    group: "hull".into(),
                    weight_kg: 10_000.0,
                    cog: Vector3::new(10.0 * i as f64, 0.0, 6.0),
                    status: ItemStatus::Design,
                    margin_pct: 2.0,
                    installed_by: None,
                })
                .unwrap();
        }
        let nominal = model.total_weight();

        // Zero uncertainty: every sample is the nominal roll-up, and a
        // Replaced item is excluded exactly as in total_weight().
        let mut with_replaced = model.clone();
        with_replaced
            .add_item(WeightItem {
                id: ItemId(99),
                name: "removed".into(),
                group: "hull".into(),
                weight_kg: 5_000.0,
                cog: Vector3::ZERO,
                status: ItemStatus::Replaced,
                margin_pct: 0.0,
                installed_by: None,
            })
            .unwrap();
        let zero = with_replaced.monte_carlo_risk(0.0, 32, 7).unwrap();
        assert!(close(zero.p50_weight_kg, nominal, 1e-9));
        assert!(close(zero.p90_weight_kg, nominal, 1e-9));
        assert!(close(zero.mean_weight_kg, nominal, 1e-9));
        assert_eq!(zero.p90_cog_shift_m, 0.0);

        // 30 % uncertainty over 4000 samples: mean ~ nominal, ordered
        // percentiles, CoG shift grows from P50 to P90.
        let risk = model.monte_carlo_risk(0.30, 4_000, 42).unwrap();
        assert!((risk.mean_weight_kg - nominal).abs() < 0.01 * nominal);
        assert!(risk.p50_weight_kg > 0.98 * nominal && risk.p50_weight_kg < 1.02 * nominal);
        assert!(risk.p90_weight_kg > risk.p50_weight_kg);
        assert!(
            risk.p90_weight_kg > nominal,
            "growth risk must exceed nominal"
        );
        assert!(risk.p50_cog_shift_m >= 0.0 && risk.p90_cog_shift_m >= risk.p50_cog_shift_m);

        // Seed determinism: same seed, same numbers; different seed,
        // different sample.
        let a = model.monte_carlo_risk(0.30, 200, 7).unwrap();
        let b = model.monte_carlo_risk(0.30, 200, 7).unwrap();
        let c = model.monte_carlo_risk(0.30, 200, 8).unwrap();
        assert_eq!(a, b);
        assert_ne!(a, c);

        // Bad inputs are rejected.
        assert!(matches!(
            model.monte_carlo_risk(-0.1, 10, 1),
            Err(WeightError::InvalidWeight(_))
        ));
        let empty = WeightModel::new(1.0, Vector3::ZERO);
        assert!(matches!(
            empty.monte_carlo_risk(0.1, 10, 1),
            Err(WeightError::EmptyModel)
        ));
    }

    /// Regression (review 7B): a duplicate item id must be rejected — a
    /// silent duplicate double-counts the mass.
    fn plain_item(id: u64) -> WeightItem {
        WeightItem {
            id: ItemId(id),
            name: "x".into(),
            group: "g".into(),
            weight_kg: 10.0,
            cog: Vector3::new(1.0, 2.0, 3.0),
            status: ItemStatus::Design,
            margin_pct: 5.0,
            installed_by: None,
        }
    }

    /// 8A28: non-finite CoG / margin are rejected by `add_item`.
    #[test]
    fn add_item_rejects_non_finite_cog_and_margin() {
        let mut m = WeightModel::new(100.0, Vector3::ZERO);
        for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            let mut it = plain_item(1);
            it.cog.y = bad;
            assert!(matches!(m.add_item(it), Err(WeightError::InvalidCog(_))));
            let mut it = plain_item(1);
            it.margin_pct = bad;
            assert!(matches!(m.add_item(it), Err(WeightError::InvalidMargin(_))));
            let mut it = plain_item(1);
            it.weight_kg = bad;
            assert!(matches!(m.add_item(it), Err(WeightError::InvalidWeight(_))));
        }
        assert!(m.items.is_empty());
        m.add_item(plain_item(1)).unwrap();
    }

    /// 8A28: an invalid `installed_by` is an error, not silently dropped.
    #[test]
    fn loader_rejects_invalid_installed_by() {
        use tpt_yard_core::json::Value;
        let mut m = WeightModel::new(100.0, Vector3::ZERO);
        let mut it = plain_item(1);
        it.installed_by = Some(ActivityId(7));
        m.add_item(it).unwrap();
        let good = m.to_json().to_string_compact();
        assert_eq!(
            WeightModel::from_json_value(&Value::parse(&good).unwrap())
                .unwrap()
                .items[0]
                .installed_by,
            Some(ActivityId(7))
        );
        for bad in ["\"seven\"", "-1", "7.5", "true", "[7]"] {
            let text = good.replace("\"installed_by\":7", &format!("\"installed_by\":{bad}"));
            assert!(
                WeightModel::from_json_value(&Value::parse(&text).unwrap()).is_err(),
                "installed_by {bad}"
            );
        }
        // Null / absent still mean "not tracked".
        let text = good.replace("\"installed_by\":7", "\"installed_by\":null");
        assert_eq!(
            WeightModel::from_json_value(&Value::parse(&text).unwrap())
                .unwrap()
                .items[0]
                .installed_by,
            None
        );
    }

    /// 8B13: NaN totals must not read as a healthy CoG.
    #[test]
    fn finite_positive_rejects_nan_and_inf() {
        assert!(finite_positive(1.0));
        assert!(!finite_positive(0.0));
        assert!(!finite_positive(-1.0));
        assert!(!finite_positive(f64::NAN));
        assert!(!finite_positive(f64::INFINITY));
        // A model whose only countable mass is NaN (built by field
        // mutation, bypassing add_item) has no defined CoG.
        let mut m = WeightModel::new(100.0, Vector3::ZERO);
        m.add_item(plain_item(1)).unwrap();
        m.items[0].weight_kg = f64::NAN;
        assert_eq!(m.centre_of_gravity(), Err(WeightError::EmptyModel));
        assert_eq!(
            m.installed_centre_of_gravity(),
            Err(WeightError::EmptyModel)
        );
        m.items[0].status = ItemStatus::Installed;
        assert_eq!(
            m.installed_centre_of_gravity(),
            Err(WeightError::EmptyModel)
        );
    }

    #[test]
    fn duplicate_item_ids_are_rejected() {
        let mut model = WeightModel::new(100.0, Vector3::ZERO);
        model
            .add_item(item(1, 100.0, Vector3::ZERO, ItemStatus::Design))
            .expect("valid weight item");
        assert!(matches!(
            model.add_item(item(1, 50.0, Vector3::ZERO, ItemStatus::Design)),
            Err(WeightError::DuplicateItem(_))
        ));
        assert_eq!(model.total_weight(), 100.0);
    }

    fn item(id: u64, kg: f64, cog: Vector3, status: ItemStatus) -> WeightItem {
        WeightItem {
            id: ItemId(id),
            name: format!("item {id}"),
            group: "a".into(),
            weight_kg: kg,
            cog,
            status,
            margin_pct: 0.0,
            installed_by: None,
        }
    }
}
