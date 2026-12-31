"""Offline discovery experiment on synthetic service listings. No tool execution."""

from dataclasses import dataclass
from statistics import median
from time import perf_counter_ns


@dataclass(frozen=True)
class Service:
    name: str
    description: str
    tools: tuple[tuple[str, str], ...]
    enabled: bool = True
    allowed: bool = True
    online: bool = True
    contact: bool = True


CASES = {
    "archive invoice": {"billing/archive_invoice"},
    "archive_invoice": {"billing/archive_invoice"},
    "file bill": {"billing/archive_invoice"},
    "invoice": {"billing/archive_invoice", "office/create_invoice"},
    "archive project": {"office/archive_project"},
    "create_invoice": {"office/create_invoice"},
    "resolve ticket": {"support/close_ticket"},
    "close_ticket": {"support/close_ticket"},
    "disabled_only": set(),
    "offline_only": set(),
    "no such tool": set(),
}


def catalog(extra):
    return (
        Service("office", "Office operations", (
            ("archive_project", "Archive project"),
            ("create_invoice", "Create invoice"),
        ) + tuple((f"project_{i:04}", "Search project data") for i in range(extra))),
        Service("billing", "Accounts", (("archive_invoice", "Archive invoice or file bill"),)),
        Service("support", "Tickets", (("close_ticket", "Resolve ticket"),)),
        Service("disabled", "", (("disabled_only", ""),), enabled=False),
        Service("offline", "", (("offline_only", ""),), online=False),
        Service("private", "", (("archive_invoice", ""),), allowed=False),
        Service("restricted", "", (("close_ticket", ""),), contact=False),
    )


def discover(services, query):
    """Simulate discover.rs service-wide substring filtering after eligibility."""
    words = query.lower().split()
    for service in services:
        if not (service.enabled and service.allowed and service.contact and service.online):
            continue
        text = " ".join(f"{name} {desc}" for name, desc in service.tools)
        scope = f"{service.name} {service.description}".lower()
        haystack = f"{scope} {text.lower()}"
        if all(word in haystack for word in words):
            for name, desc in service.tools:
                yield f"{service.name}/{name}", desc


def rank(rows, query, strategy):
    query = query.lower().strip()
    if not query or strategy == "current":
        return rows
    words = query.split()

    def score(row):
        key, desc = row
        name = key.split("/")[1].lower()
        exact = name == query
        if strategy == "exact":
            return (not exact,)
        text = f"{name} {desc.lower()}"
        return not exact, -sum(word in text for word in words), key

    ordered = sorted(rows, key=score)
    if strategy == "bounded":
        def phrase(row):
            key, desc = row
            name = key.split("/")[1].lower()
            return name != query, query not in name.replace("_", " "), query not in desc.lower()

        ordered[:20] = sorted(ordered[:20], key=phrase)
    return ordered


def page(rows, offset=0, size=5):
    selected = rows[offset:offset + size]
    end = offset + len(selected)
    return selected, end if end < len(rows) else None


def timings(samples):
    ordered = sorted(samples)
    return round(median(ordered) / 1000, 1), round(ordered[(95 * len(ordered) - 1) // 100] / 1000, 1)


def response_bytes(services, query, visible, more):
    """Use the same service headers and tool lines for each comparison."""
    descriptions = {s.name: s.description for s in services}
    lines = []
    previous = None
    for key, desc in visible:
        service, name = key.split("/")
        if service != previous:
            lines.append(f"## {service} ({service})\nStatus: online\n{descriptions[service]}\n\nTools:\n")
            previous = service
        lines.append(f"  - {name}: {desc}\n")
    if more is not None:
        lines.append(f"Next offset: {more}\n")
    if not lines:
        lines.append(f'No services matched query "{query}".')
    return len("".join(lines).encode())


def measure(services, strategy, repeats=31):
    discovery, ranking = [], []
    hits, recalls, sizes, misses = [], [], [], []
    for query, expected in CASES.items():
        for _ in range(repeats):
            rows = ordered = None
            start = perf_counter_ns()
            rows = list(discover(services, query))
            split = perf_counter_ns()
            ordered = rank(rows, query, strategy)
            end = perf_counter_ns()
            discovery.append(split - start)
            ranking.append(end - split)
        keys = [key for key, _ in ordered]
        hit = keys[0] in expected if keys else not expected
        hits.append(hit)
        if not hit:
            misses.append(query)
        if expected:
            recalls.append(len(expected.intersection(keys[:5])) / len(expected))
        visible, more = (ordered, None) if strategy == "current" else page(ordered)
        sizes.append(response_bytes(services, query, visible, more))
    return dict(top1=sum(hits), cases=len(hits), recall5=round(sum(recalls) / len(recalls), 3),
                mean_listing_bytes=round(sum(sizes) / len(sizes)), discovery_us=timings(discovery),
                ranking_us=timings(ranking), misses=misses)


if __name__ == "__main__":
    for count in (0, 1000):
        for method in ("current", "exact", "lexical", "bounded"):
            print(count + 4, method, measure(catalog(count), method))
