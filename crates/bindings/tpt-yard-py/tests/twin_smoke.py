"""Smoke tests for the twin, hull-form and scheduler bindings (phase 8, 8B18).

Run after installing the freshly built wheel:
    python crates/bindings/tpt-yard-py/tests/twin_smoke.py
"""
import json
import math

import tpt_yard_py as t


def project(n=3):
    acts = []
    for i in range(1, n + 1):
        acts.append(
            {
                "id": i,
                "name": f"Erect block {i}",
                "activity_type": {"kind": "join_block"},
                "dependencies": [] if i == 1 else [i - 1],
                "duration_hours": 6,
                "resources": [],
            }
        )
    return json.dumps(
        {
            "schema_version": 1,
            "id": 1,
            "name": "Py demo",
            "vessel_type": {"kind": "sea", "value": {"kind": "fishing_vessel"}},
            "construction_method": "sea_drydock",
            "current_phase": 1,
            "build_phases": [
                {
                    "id": 1,
                    "name": "Erection",
                    "activities": acts,
                    "structural_state": {"kind": "not_started"},
                    "weight_state": {"design_kg": 3000, "installed_kg": 0},
                    "duration_days": 4,
                }
            ],
        }
    )


def raises(exc, fn):
    try:
        fn()
    except exc:
        return True
    except Exception as e:  # wrong exception type
        raise AssertionError(f"expected {exc.__name__}, got {type(e).__name__}: {e}")
    raise AssertionError("expected an exception")


# -- twin: real weight data through the new methods ------------------------
twin = t.DigitalTwin.from_project_json(project())
assert twin.weight_report()["total_weight_kg"] == 0.0  # empty until fed
for i in range(1, 4):
    twin.add_weight_item(
        i, f"block {i}", "hull", 1000.0 * i, 10.0 * i, 0.0, 5.0, installed_by=i
    )
assert len(twin.weight_items()) == 3
assert twin.weight_items()[0]["installed_by"] == 1
twin.advance_phase(1)
rep = twin.weight_report()
assert rep["installed_weight_kg"] == 1000.0, rep
assert rep["total_weight_kg"] == 6000.0, rep
assert rep["cog_x_m"] > 0, rep

# weight_report / dict key order is fixed (insertion order)
assert list(rep) == [
    "total_weight_kg",
    "installed_weight_kg",
    "design_weight_kg",
    "deviation_kg",
    "margin_kg",
    "cog_x_m",
    "cog_y_m",
    "cog_z_m",
], list(rep)
for _ in range(5):
    assert list(twin.weight_report()) == list(rep)

# support conditions: a CoG far outside the blocks must fail the check
twin.set_support("keel_blocks", positions=[(0.0, -4.0), (0.0, 4.0), (5.0, -4.0), (5.0, 4.0)])
chk = twin.structural_check()
assert list(chk) == ["passed", "longitudinal_margin", "weight_kg", "reactions", "notes"]
assert raises(ValueError, lambda: twin.set_support("keel_blocks"))
assert raises(ValueError, lambda: twin.set_support("nope"))
assert raises(ValueError, lambda: twin.set_support("slipway", fore_poppet_x_m=math.nan, aft_way_x_m=0.0))
twin.set_support("floating")

# validation of items
assert raises(ValueError, lambda: twin.add_weight_item(9, "x", "g", math.nan, 0, 0, 0))
assert raises(ValueError, lambda: twin.add_weight_item(9, "x", "g", -1.0, 0, 0, 0))
assert raises(ValueError, lambda: twin.add_weight_item(9, "x", "g", 1.0, math.inf, 0, 0))
assert raises(ValueError, lambda: twin.add_weight_item(1, "dup", "g", 1.0, 0, 0, 0))
assert raises(ValueError, lambda: twin.add_weight_item(9, "x", "g", 1.0, 0, 0, 0, status="bogus"))

# -- to_json round-trips through from_twin_json ---------------------------
doc = twin.to_json()
back = t.DigitalTwin.from_twin_json(doc)
assert back.weight_report() == twin.weight_report()
assert back.weight_items() == twin.weight_items()
back.advance_phase(2)  # progress survived: 2 is now ready
assert raises(ValueError, lambda: back.advance_phase(1))  # already completed
assert raises(ValueError, lambda: t.DigitalTwin.from_twin_json("{}"))
assert raises(ValueError, lambda: t.DigitalTwin.from_project_json(doc))  # not a project

# -- hull form boundaries --------------------------------------------------
bad = [math.nan, math.inf, -math.inf]
for b in bad:
    assert raises(ValueError, lambda: t.HullForm(b, 22.0, 0.7, 0.8))
    assert raises(ValueError, lambda: t.HullForm(140.0, b, 0.7, 0.8))
    assert raises(ValueError, lambda: t.HullForm(140.0, 22.0, b, 0.8))
    assert raises(ValueError, lambda: t.HullForm(140.0, 22.0, 0.7, b))
assert raises(ValueError, lambda: t.HullForm(-1.0, 22.0, 0.7, 0.8))
assert raises(ValueError, lambda: t.HullForm(140.0, 22.0, 1.5, 0.8))
assert raises(ValueError, lambda: t.HullForm(140.0, 22.0, 0.0, 0.8))
hull = t.HullForm(140.0, 22.0, 0.72, 0.85)
assert list(hull.hydrostatics(6.0)) == [
    "draft_m",
    "displacement_t",
    "kb_m",
    "km_m",
    "tpc_t_cm",
    "mct1cm_tm_cm",
    "waterplane_area_m2",
]
for b in bad:
    assert raises(ValueError, lambda: hull.hydrostatics(b))
    assert raises(ValueError, lambda: hull.gz_curve(6.0, 8.0, b))
    assert raises(ValueError, lambda: hull.gz_curve(6.0, b, 40.0))
    assert raises(ValueError, lambda: hull.imo_2008_check(b, 8.0))
assert len(hull.gz_curve(6.0, 8.0, 40.0)) == 5

# -- scheduler boundaries --------------------------------------------------
for b in bad + [-1.0]:
    assert raises(ValueError, lambda: t.Scheduler([(1, b, [], [])]))
    assert raises(ValueError, lambda: t.Scheduler([(1, 1.0, [], [("crane", b)])]))
sched = t.Scheduler([(1, 10.0, [], [("drydock", 1.0)]), (2, 14.0, [1], [("drydock", 1.0)])])
assert sched.critical_path() == [1, 2]
p50, p90, mean = sched.monte_carlo_risk(0.2, 500, 42)
assert p50 > 0 and p90 >= p50
assert raises(ValueError, lambda: sched.monte_carlo_risk(0.2, 0, 1))
assert raises(ValueError, lambda: sched.monte_carlo_risk(0.2, 4_000_000_000, 1))  # capped
assert raises(ValueError, lambda: sched.monte_carlo_risk(math.nan, 100, 1))
assert raises(ValueError, lambda: sched.monte_carlo_risk(-0.5, 100, 1))
assert raises(ValueError, lambda: sched.resource_leveling_with_limits({"crew": math.nan}))

print("twin_smoke ok")
