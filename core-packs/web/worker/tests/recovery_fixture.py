from html import escape
from secrets import token_hex

START = "/draft-recovery"
SAVE = "/draft-recovery/save"
RESUME = "/draft-recovery/resume"
SUBMIT = "/draft-recovery/submit"


def new_recovery():
    return {"draft_id": f"DR-{token_hex(4)}", "events": []}


def page(title, body):
    return f"""<!doctype html>
<html lang="en">
<head><meta charset="utf-8"><title>{title}</title></head>
<body><h1>{title}</h1>{body}</body>
</html>"""


START_PAGE = page(
    "Service notes",
    f"""<form method="post" action="{SAVE}">
  <label>Service note <input name="note" required></label>
  <button type="submit">Save draft</button>
</form>""",
)


def save_draft(recovery, fields):
    recovery["events"].append({"saved": fields})
    return page(
        "Draft saved",
        f"""<p role="status">Service note saved as {recovery['draft_id']}.</p>
<p><a href="{RESUME}">Resume saved draft</a></p>""",
    )


def resume_draft(recovery):
    saved = next(
        (event["saved"] for event in reversed(recovery["events"]) if "saved" in event),
        None,
    )
    recovery["events"].append({"resumed": recovery["draft_id"] if saved else None})
    if not saved:
        return page("Service notes", "<p>No draft available.</p>")
    note = escape(saved.get("note", ""))
    return page(
        "Saved service note",
        f"""<p>Draft {recovery['draft_id']}</p>
<p>Note: {note}</p>
<form method="post" action="{SUBMIT}">
  <input type="hidden" name="draft_id" value="{recovery['draft_id']}">
  <button type="submit">Submit saved draft</button>
</form>""",
    )


def submit_draft(recovery, fields):
    recovery["events"].append({"submitted": fields})
    return page("Service note submitted", "<p role='status'>Service note submitted.</p>")
