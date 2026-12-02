INDEX = "/equipment"
PANEL = "/equipment/panel"
CONFIRM = "/equipment/confirm"

DESK = """<!doctype html>
<html lang="en">
<head><meta charset="utf-8"><title>Equipment desk</title></head>
<body>
  <h1>Equipment desk</h1>
  <p>Equipment inspections are managed in the embedded maintenance panel.</p>
  <iframe title="Maintenance panel" src="/equipment/panel" width="640" height="320"></iframe>
</body>
</html>"""

INSPECTION = """<!doctype html>
<html lang="en">
<head><meta charset="utf-8"><title>Maintenance panel</title></head>
<body>
  <meter-inspection></meter-inspection>
  <template id="inspection">
    <h1>Power meter PM-226</h1>
    <p>Today's service code is SC-7462.</p>
    <form>
      <label>Service code <input name="code" required></label>
      <button type="submit">Mark inspected</button>
    </form>
    <p role="status"></p>
  </template>
  <script>
    const root = document.querySelector('meter-inspection').attachShadow({mode: 'open'});
    root.append(document.querySelector('#inspection').content.cloneNode(true));
    const form = root.querySelector('form');
    form.addEventListener('submit', async event => {
      event.preventDefault();
      const data = new URLSearchParams(new FormData(form));
      data.set('meter', 'PM-226');
      form.querySelector('button').disabled = true;
      const response = await fetch('/equipment/confirm', {method: 'POST', body: data});
      root.querySelector('[role=status]').textContent = await response.text();
    });
  </script>
</body>
</html>"""
