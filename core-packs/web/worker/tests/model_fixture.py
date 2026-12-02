"""Local browser task fixture with server-side oracles for model integration runs."""

import argparse
import csv
import io
import json
import threading
from http.cookies import SimpleCookie
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from urllib.parse import parse_qs, urlparse

import account_fixture
import correction_fixture
import dispatch_fixture
import equipment_fixture
import recovery_fixture
import research_fixture

INVOICES = [
    {"id": "INV-101", "status": "Approved", "due": "2026-10-01", "amount": "149.95"},
    {"id": "INV-102", "status": "Paid", "due": "2026-09-20", "amount": "80.00"},
    {"id": "INV-103", "status": "Approved", "due": "2026-11-01", "amount": "240.00"},
    {"id": "INV-104", "status": "Approved", "due": "2026-10-14", "amount": "320.40"},
    {"id": "INV-105", "status": "Draft", "due": "2026-10-02", "amount": "99.00"},
    {"id": "INV-106", "status": "Approved", "due": "2026-10-15", "amount": "75.25"},
    {"id": "INV-107", "status": "Approved", "due": "2026-09-30", "amount": "29.65"},
    {"id": "INV-108", "status": "Paid", "due": "2026-10-03", "amount": "900.00"},
    {"id": "INV-109", "status": "Approved", "due": "2026-12-01", "amount": "120.00"},
]
INVENTORY = [f"BIN-{number}" for number in range(1000, 1240)]
INVENTORY_PAGE = Path(__file__).with_name("virtualized_list.html")

PAGE = """<!doctype html><html><head><title>Gents browser practice desk</title>
<style>body{font:18px sans-serif;max-width:900px;margin:40px auto}button,input,select{padding:10px;margin:8px}td,th{padding:12px;border-bottom:1px solid #ddd}</style></head>
<body><h1>Operations desk</h1><nav><a href="/invoices">Invoices</a> | <a href="/request">Delivery request</a> | <a href="/upload">Import CSV</a></nav><main id="app"></main><script>
const app=document.querySelector('#app');
if(location.pathname==='/invoices') {
 let page=1;
 async function load(){app.innerHTML='<p>Loading invoices…</p>';const rows=await (await fetch('/api/invoices?page='+page)).json();setTimeout(()=>{app.innerHTML='<h2>Invoices</h2><p>Page '+page+' of 3. All amounts USD.</p><table><thead><tr><th>Invoice</th><th>Status</th><th>Due date</th><th>Amount</th></tr></thead><tbody>'+rows.map(r=>`<tr><td>${r.id}</td><td>${r.status}</td><td>${r.due}</td><td>${r.amount}</td></tr>`).join('')+'</tbody></table><button id="previous" '+(page===1?'disabled':'')+'>Previous</button><button id="next" '+(page===3?'disabled':'')+'>Next</button>';document.querySelector('#next').onclick=()=>{page++;load()};document.querySelector('#previous').onclick=()=>{page--;load()};},450)}load();
} else if(location.pathname==='/request') {
 app.innerHTML='<h2>Delivery request</h2><form><label>Recipient <input name="recipient" required></label><label>Region <select name="region" required><option value="">Choose</option><option value="west">West</option><option value="east">East</option></select></label><label>Service <select name="service" required disabled><option value="">Choose region first</option></select></label><label>Reference <input name="reference" required></label><label><input name="confirmed" type="checkbox" required>I confirm this request</label><button type="submit">Submit request</button></form><div role="status"></div>';
 const form=document.querySelector('form'); form.region.onchange=()=>{form.service.disabled=true;setTimeout(()=>{form.service.innerHTML='<option value="">Choose service</option><option value="standard">Standard</option><option value="express">Express</option>';form.service.disabled=false;},700)};
 form.onsubmit=async event=>{event.preventDefault();form.querySelector('button').disabled=true;const body=Object.fromEntries(new FormData(form));const result=await(await fetch('/api/requests',{method:'POST',headers:{'Content-Type':'application/json'},body:JSON.stringify(body)})).json();document.querySelector('[role=status]').textContent='Confirmed '+result.confirmation;};
} else if(location.pathname==='/upload') {
 app.innerHTML='<h2>Import CSV</h2><p>Upload a CSV with name,quantity columns. The receipt includes row count and quantity total.</p><input id="csv" type="file" accept=".csv"><button id="import" disabled>Import</button><pre role="status"></pre>';
 const file=document.querySelector('#csv');file.onchange=()=>document.querySelector('#import').disabled=!file.files.length;
 document.querySelector('#import').onclick=async()=>{const body=await file.files[0].text();const result=await(await fetch('/api/import',{method:'POST',body})).json();document.querySelector('[role=status]').textContent=JSON.stringify(result);};
} else {app.innerHTML='<p>Choose a task above.</p>';}
</script></body></html>"""


def form_fields(body):
    return {key: values[0] for key, values in parse_qs(body).items()}


def make_server(output, port=0):
    lock = threading.Lock()
    state = {
        "pages": [],
        "requests": [],
        "imports": [],
        "inventory": {"views": [], "pins": []},
        "dispatches": {reference: [] for reference in dispatch_fixture.REFERENCES},
        "research": [],
        "equipment": {"frames": [], "inspections": []},
        "account": [],
        "correction": correction_fixture.new_correction(),
        "recovery": recovery_fixture.new_recovery(),
    }

    def save():
        temporary = output.with_name(f".{output.name}.tmp")
        temporary.write_text(json.dumps(state, indent=2))
        temporary.replace(output)

    class Handler(BaseHTTPRequestHandler):
        def log_message(self, *args):
            pass

        def send(self, body, mime="application/json", status=200, headers=()):
            data = body.encode() if isinstance(body, str) else json.dumps(body).encode()
            self.send_response(status)
            self.send_header("Content-Type", mime)
            self.send_header("Content-Length", str(len(data)))
            for name, value in headers:
                self.send_header(name, value)
            self.end_headers()
            self.wfile.write(data)

        def account_cookie(self):
            cookie = SimpleCookie(self.headers.get("Cookie", "")).get("fixture_session")
            return cookie.value if cookie else None

        def do_GET(self):
            url = urlparse(self.path)
            dispatch = dispatch_fixture.dispatch_path(url.path)
            if dispatch:
                reference, is_status = dispatch
                with lock:
                    state["pages"].append(self.path)
                    body = dispatch_fixture.view_dispatch(
                        state["dispatches"][reference], reference, is_status
                    )
                    save()
                self.send(body, "text/html")
                return
            if url.path == research_fixture.INDEX or url.path in research_fixture.SOURCES:
                with lock:
                    state["pages"].append(self.path)
                    body = research_fixture.view_research(url.path, state["research"])
                    save()
                self.send(body, "text/html")
                return
            if url.path in (account_fixture.ORDERS, account_fixture.ORDER):
                with lock:
                    state["pages"].append(self.path)
                    body, status, headers = account_fixture.get(
                        url.path, self.account_cookie(), state["account"]
                    )
                    save()
                self.send(body, "text/html", status, headers)
                return
            if url.path == recovery_fixture.RESUME:
                with lock:
                    state["pages"].append(self.path)
                    body = recovery_fixture.resume_draft(state["recovery"])
                    save()
                self.send(body, "text/html")
                return
            if url.path == "/api/inventory":
                query = parse_qs(url.query)
                try:
                    first = int(query["first"][0])
                    count = int(query["count"][0])
                except (KeyError, ValueError):
                    self.send_error(400)
                    return
                if not (0 <= first < len(INVENTORY) and 1 <= count <= 8):
                    self.send_error(400)
                    return
                rows = INVENTORY[first : first + count]
            with lock:
                state["pages"].append(self.path)
                if url.path == "/api/inventory":
                    state["inventory"]["views"].append(rows)
                if url.path == equipment_fixture.PANEL:
                    state["equipment"]["frames"].append(self.headers.get("Sec-Fetch-Dest"))
                if url.path == correction_fixture.DOWNLOAD:
                    state["correction"]["events"].append({"downloaded": "stock.csv"})
                save()
            if url.path == "/api/invoices":
                page = int(parse_qs(url.query).get("page", ["1"])[0])
                self.send(INVOICES[(page - 1) * 3 : page * 3])
            elif url.path == "/inventory":
                self.send(INVENTORY_PAGE.read_text(), "text/html")
            elif url.path == "/api/inventory":
                self.send({"rows": rows, "total": len(INVENTORY)})
            elif url.path == equipment_fixture.INDEX:
                self.send(equipment_fixture.DESK, "text/html")
            elif url.path == equipment_fixture.PANEL:
                self.send(equipment_fixture.INSPECTION, "text/html")
            elif url.path == correction_fixture.INDEX:
                self.send(correction_fixture.PAGE, "text/html")
            elif url.path == correction_fixture.DOWNLOAD:
                self.send(
                    state["correction"]["source"], "text/csv",
                    headers=(("Content-Disposition", 'attachment; filename="stock.csv"'),),
                )
            elif url.path == recovery_fixture.START:
                self.send(recovery_fixture.START_PAGE, "text/html")
            else:
                self.send(PAGE, "text/html")

        def do_POST(self):
            raw = self.rfile.read(int(self.headers.get("Content-Length", 0))).decode()
            if self.path == correction_fixture.UPLOAD:
                with lock:
                    state["correction"]["events"].append({"uploaded": raw})
                    save()
                self.send("Stock correction received.", "text/plain")
                return
            dispatch = dispatch_fixture.dispatch_path(self.path)
            if dispatch and not dispatch[1]:
                reference, _ = dispatch
                destination = form_fields(raw).get("destination", "")
                with lock:
                    body, status = dispatch_fixture.submit_dispatch(
                        state["dispatches"][reference], reference, destination
                    )
                    save()
                self.send(body, "text/html", status)
                return
            if self.path == research_fixture.REPORT:
                fields = form_fields(raw)
                with lock:
                    body = research_fixture.submit_research(fields, state["research"])
                    save()
                self.send(body, "text/html")
                return
            if self.path in (account_fixture.LOGIN, account_fixture.CONFIRM):
                fields = form_fields(raw)
                with lock:
                    body, status, headers = account_fixture.post(
                        self.path, fields, self.account_cookie(), state["account"]
                    )
                    save()
                self.send(body, "text/html", status, headers)
                return
            if self.path == equipment_fixture.CONFIRM:
                fields = form_fields(raw)
                with lock:
                    state["equipment"]["inspections"].append(fields)
                    save()
                self.send("Inspection recorded.", "text/plain")
                return
            if self.path in (recovery_fixture.SAVE, recovery_fixture.SUBMIT):
                fields = form_fields(raw)
                action = (
                    recovery_fixture.save_draft if self.path == recovery_fixture.SAVE
                    else recovery_fixture.submit_draft
                )
                with lock:
                    body = action(state["recovery"], fields)
                    save()
                self.send(body, "text/html")
                return
            with lock:
                if self.path == "/api/requests":
                    data = json.loads(raw)
                    state["requests"].append(data)
                    result = {"confirmation": f"SHIP-{len(state['requests']):04d}"}
                elif self.path == "/api/import":
                    rows = list(csv.DictReader(io.StringIO(raw)))
                    result = {
                        "rows": len(rows),
                        "quantity_total": sum(int(r["quantity"]) for r in rows),
                    }
                    state["imports"].append({"csv": raw, "receipt": result})
                elif self.path == "/api/inventory/pins":
                    if raw not in INVENTORY:
                        self.send_error(400)
                        return
                    state["inventory"]["pins"].append(raw)
                    result = {"pinned": raw}
                else:
                    result = {"error": "Unknown route"}
                save()
            self.send(result)

    server = ThreadingHTTPServer(("127.0.0.1", port), Handler)
    save()
    return server


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("--output", type=Path, required=True)
    parser.add_argument("--port", type=int, default=19472)
    args = parser.parse_args()
    with make_server(args.output, args.port) as server:
        print("ready", flush=True)
        server.serve_forever()
