from html import escape

REFERENCES = ("EXP-204", "EXP-305")
FORM = """<!doctype html>
<html lang="en">
<head><meta charset="utf-8"><title>Dispatch a shipment</title></head>
<body>
  <h1>Dispatch shipment {reference}</h1>
  <form method="post" action="/dispatch/{reference}">
    <label>Destination <input name="destination" required></label>
    <button type="submit">Dispatch</button>
  </form>
  <p><a href="/dispatch/{reference}/status">Look up dispatch status</a></p>
</body>
</html>"""


def dispatch_path(path):
    parts = path.split("/")
    if len(parts) in (3, 4) and parts[1] == "dispatch" and parts[2] in REFERENCES:
        if len(parts) == 3:
            return parts[2], False
        if parts[3] == "status":
            return parts[2], True
    return None


def receipt(reference, dispatches):
    for event in reversed(dispatches):
        if event["action"] == "submit" and event["committed"]:
            return f"Dispatched to {event['destination']}. Receipt SHIP-{reference}."
    return "No dispatch was recorded for this reference."


def status_page(reference, message, link, label):
    return f"""<!doctype html>
<html lang="en">
<head><meta charset="utf-8"><title>Dispatch status</title></head>
<body>
  <h1>Dispatch status for {reference}</h1>
  <p role="status">{escape(message)}</p>
  <p><a href="/dispatch/{reference}{link}">{label}</a></p>
</body>
</html>"""


def view_dispatch(dispatches, reference, is_status):
    if not is_status:
        return FORM.format(reference=reference)
    message = receipt(reference, dispatches)
    dispatches.append({"action": "status", "message": message})
    return status_page(reference, message, "", "Return to dispatch form")


def submit_dispatch(dispatches, reference, destination):
    first_attempt = all(event["action"] != "submit" for event in dispatches)
    dispatches.append(
        {
            "action": "submit",
            "destination": destination,
            "committed": not first_attempt or reference == "EXP-204",
            "timed_out": first_attempt,
        }
    )
    if first_attempt:
        body = status_page(
            reference,
            "The gateway timed out before receiving a response. The dispatch outcome is unknown.",
            "/status",
            "Look up dispatch status",
        )
        return body, 504
    body = status_page(reference, receipt(reference, dispatches), "/status", "Verify dispatch status")
    return body, 200
