"""Harbor custom agent and FrontierHarness job helpers for Gents."""

from __future__ import annotations

from typing import Any

__all__ = ["GentsAgent"]


def __getattr__(name: str) -> Any:
    if name == "GentsAgent":
        from .gents_agent import GentsAgent

        return GentsAgent
    raise AttributeError(f"module {__name__!r} has no attribute {name!r}")
