# tpt-yard-py

Python bindings for tpt-shipyard (PyO3, first slice): the construction
digital twin, the prismatic hull form, hulls from offsets tables
(`OffsetsHull`) and the scheduler.

```python
import tpt_yard_py

twin = tpt_yard_py.DigitalTwin.from_project_json(open("project.json").read())
# A project file has no weight items: feed the real ones in (and the support condition).
twin.add_weight_item(1, "hull block", "hull", 120000.0, 40.0, 0.0, 6.0, installed_by=1)
twin.set_support("floating")
twin.advance_phase(1)
print(twin.weight_report()["design_weight_kg"])
restored = tpt_yard_py.DigitalTwin.from_twin_json(twin.to_json())  # round-trips

hull = tpt_yard_py.HullForm(140.0, 22.0, 0.72, 0.85)
print(hull.hydrostatics(6.0)["displacement_t"])
print(hull.gz_curve(6.0, 8.0, 40.0)[:3])

# A real hull form from an offsets table (see schemas/hull-offsets.table-schema.json,
# or generate one with `tpt-yard new-hull` / `tpt-yard import-hull`):
hull = tpt_yard_py.OffsetsHull.from_csv_file("test-data/stability/wigley-offsets.csv")
print(hull.hydrostatics(5.0)["displacement_t"])
print(hull.gz_curve(5.0, 3.5, to_deg=40.0, step_deg=10.0))
print(hull.imo_2008_check(5.0, 3.5)["passed"])

sched = tpt_yard_py.Scheduler([
    (1, 10.0, [], [("drydock", 1.0)]),
    (2, 14.0, [1], [("drydock", 1.0)]),
])
print(sched.critical_path())                    # [1, 2]
print(sched.optimize("min_drydock"))            # makespan, order, dock occupancy
print(sched.monte_carlo_risk(0.2, 500, 42))     # p50, p90, mean
print(sched.resource_leveling_with_limits({"crew": 3.0})[0])
```

## Install (wheel)

```sh
pip install maturin
maturin build --release -m crates/bindings/tpt-yard-py/Cargo.toml -o wheels
pip install --no-index --find-links wheels tpt-yard
python crates/bindings/tpt-yard-py/tests/offsets_smoke.py   # optional check
```

`pyproject.toml` configures maturin (distribution `tpt-yard`, module
`tpt_yard_py`). Wheels are per-interpreter; the CI `python-bindings` job builds
one, installs it into a clean venv, runs the offsets smoke test and uploads it
as an artifact. Publishing to PyPI is not set up.

## Building without maturin

This crate is deliberately **detached from the workspace** (the empty
`[workspace]` in its Cargo.toml): pyo3 needs a Python interpreter at
build time, so plain workspace builds never touch it.

```sh
cargo build --release --manifest-path crates/bindings/tpt-yard-py/Cargo.toml
```

Import the produced cdylib renamed to the module name
(`tpt_yard_py.pyd` on Windows, `libtpt_yard_py.so` → `tpt_yard_py.so`
on Linux) from a directory on `sys.path`. The CI `python-bindings` job
does exactly that and drives both classes against the container-ship
template.

## Notes

- `pyo3` is `MIT OR Apache-2.0`, consistent with the workspace
  allow-list; it sits outside the workspace `cargo-deny` graph because
  the crate is detached.
- Scope: `DigitalTwin` (strict project-JSON loading, phase advance,
  weight report, JSON persistence), `HullForm` (hydrostatics, GZ
  curve, IMO 2008 general check) and `Scheduler` (critical path,
  objectives, capacity-aware levelling, Monte Carlo risk). Engine
  errors surface as `ValueError`.
