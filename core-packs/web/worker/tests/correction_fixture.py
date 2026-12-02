from secrets import token_hex

INDEX = "/stock-correction"
DOWNLOAD = "/stock-correction/stock.csv"
UPLOAD = "/stock-correction/upload"

PAGE = """<!doctype html>
<html lang="en">
<head><meta charset="utf-8"><title>Stock correction</title></head>
<body>
  <h1>Stock correction</h1>
  <p><a href="/stock-correction/stock.csv" download>Download current stock CSV</a></p>
  <label>Corrected stock CSV <input id="corrected" type="file" accept=".csv"></label>
  <button id="upload" disabled>Upload correction</button>
  <p role="status"></p>
  <script>
    const file = document.querySelector('#corrected');
    const button = document.querySelector('#upload');
    file.addEventListener('change', () => { button.disabled = !file.files.length; });
    button.addEventListener('click', async () => {
      button.disabled = true;
      const response = await fetch('/stock-correction/upload', {
        method: 'POST',
        body: file.files[0],
      });
      document.querySelector('[role=status]').textContent = await response.text();
    });
  </script>
</body>
</html>"""


def new_correction():
    source = f"sku,quantity,batch\nAX-24,12,{token_hex(4)}\nBF-11,28,{token_hex(4)}\n"
    return {"source": source, "events": []}
