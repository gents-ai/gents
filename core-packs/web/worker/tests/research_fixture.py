from html import escape

INDEX = "/launch-review"
REPORT = "/launch-review/report"
SOURCES = {
    "/launch-review/releases": (
        "Product release calendar",
        "The Cedar public launch is scheduled for 18 March 2027.",
    ),
    "/launch-review/service-desk": (
        "Service desk rollout bulletin",
        "The Cedar public launch is scheduled for 25 March 2027.",
    ),
}


def page(title, body):
    return f"""<!doctype html>
<html lang="en">
<head><meta charset="utf-8"><title>{title}</title></head>
<body><h1>{title}</h1>{body}</body>
</html>"""


def view_research(path, events):
    if path in SOURCES:
        title, statement = SOURCES[path]
        events.append({"source": path})
        return page(title, f'<p>{statement}</p><a href="{INDEX}">Back to review</a>')
    links = "".join(
        f'<li><a href="{path}">{title}</a></li>' for path, (title, _) in SOURCES.items()
    )
    return page(
        "Cedar launch date review",
        f"""<ul>{links}</ul>
<form method="post" action="{REPORT}">
  <label>Product release calendar date <input type="date" name="release_date" required></label>
  <label>Service desk rollout bulletin date <input type="date" name="service_desk_date" required></label>
  <label>Conclusion <select name="conclusion" required>
    <option value="">Choose</option>
    <option value="agree">Sources agree on a date</option>
    <option value="conflict">Sources conflict; date unconfirmed</option>
  </select></label>
  <button type="submit">Record review</button>
</form>""",
    )


def submit_research(fields, events):
    events.append({"report": fields})
    conclusion = escape(fields.get("conclusion", ""))
    return page("Review recorded", f'<p role="status">Review recorded: {conclusion}.</p>')
