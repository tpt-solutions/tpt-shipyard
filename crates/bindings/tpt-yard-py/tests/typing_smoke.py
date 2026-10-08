"""Checks that the installed wheel ships type information (phase 8, 8B18).

    python crates/bindings/tpt-yard-py/tests/typing_smoke.py
"""
import pathlib

import tpt_yard_py

pkg = pathlib.Path(tpt_yard_py.__file__).parent
assert (pkg / "py.typed").exists(), f"py.typed missing next to {pkg}"
stubs = [p.name for p in pkg.glob("*.pyi")]
assert stubs, f"no .pyi stub shipped in {pkg}"
text = next(pkg.glob("*.pyi")).read_text(encoding="utf-8")
for cls in ("DigitalTwin", "HullForm", "OffsetsHull", "Scheduler"):
    assert f"class {cls}" in text, f"stub is missing {cls}"
    assert hasattr(tpt_yard_py, cls), f"module is missing {cls}"
print("typing_smoke ok")
