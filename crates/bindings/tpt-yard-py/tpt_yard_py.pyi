"""Type stubs for the tpt_yard_py extension module."""

from typing import Any, Optional

class DigitalTwin:
    @staticmethod
    def from_project_json(project_json: str) -> "DigitalTwin": ...
    @staticmethod
    def from_twin_json(twin_json: str) -> "DigitalTwin": ...
    def add_weight_item(
        self,
        id: int,
        name: str,
        group: str,
        weight_kg: float,
        cog_x_m: float,
        cog_y_m: float,
        cog_z_m: float,
        status: str = "design",
        margin_pct: float = 0.0,
        installed_by: Optional[int] = None,
    ) -> None: ...
    def weight_items(self) -> list[dict[str, Any]]: ...
    def set_support(
        self,
        kind: str,
        positions: Optional[list[tuple[float, float]]] = None,
        fore_poppet_x_m: Optional[float] = None,
        aft_way_x_m: Optional[float] = None,
    ) -> None: ...
    def advance_phase(self, activity_id: int) -> None: ...
    def to_json(self) -> str: ...
    def weight_report(self) -> dict[str, float]: ...
    def structural_check(self) -> dict[str, Any]: ...

class HullForm:
    def __init__(self, loa_m: float, boa_m: float, cb: float, cwp: float) -> None: ...
    def hydrostatics(self, draft_m: float) -> dict[str, float]: ...
    def gz_curve(
        self, draft_m: float, kg_m: float, to_deg: float
    ) -> list[tuple[float, float]]: ...
    def imo_2008_check(self, draft_m: float, kg_m: float) -> dict[str, float]: ...

class OffsetsHull:
    @staticmethod
    def from_csv(text: str) -> "OffsetsHull": ...
    @staticmethod
    def from_csv_file(path: str) -> "OffsetsHull": ...
    def hydrostatics(self, draft_m: float) -> dict[str, float]: ...
    def gz_curve(
        self,
        draft_m: float,
        kg_m: float,
        to_deg: float = 60.0,
        step_deg: float = 5.0,
        free_surface_moment_tm: float = 0.0,
    ) -> list[tuple[float, float]]: ...
    def imo_2008_check(
        self,
        draft_m: float,
        kg_m: float,
        free_surface_moment_tm: float = 0.0,
    ) -> dict[str, float]: ...

class Scheduler:
    def __init__(
        self,
        activities: list[tuple[int, float, list[int], list[tuple[str, float]]]],
    ) -> None: ...
    def critical_path(self) -> list[int]: ...
    def optimize(self, objective: str) -> tuple[float, list[int], Optional[float]]: ...
    def resource_leveling_with_limits(
        self, limits: dict[str, float]
    ) -> tuple[float, list[int], list[tuple[str, float]], list[str]]: ...
    def monte_carlo_risk(
        self, uncertainty_frac: float, samples: int, seed: int
    ) -> tuple[float, float, float]: ...
