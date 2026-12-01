ORDERS = "/account/orders"
ORDER = "/account/orders/ORD-512"
LOGIN = "/account/login"
CONFIRM = "/account/orders/ORD-512/acknowledge"


def page(title, content):
    return f"""<!doctype html>
<html lang="en">
<head><meta charset="utf-8"><title>{title}</title></head>
<body><h1>{title}</h1>{content}</body>
</html>"""


def sign_in(message):
    return page(
        "Sign in to order desk",
        f"""<p role="status">{message}</p>
<form method="post" action="{LOGIN}">
  <label>Username <input name="username" autocomplete="username" required></label>
  <label>Password <input name="password" type="password" autocomplete="current-password" required></label>
  <button type="submit">Sign in</button>
</form>""",
    )


def orders():
    return page("My orders", f'<p><a href="{ORDER}">Order ORD-512</a></p>')


def order():
    return page(
        "Order ORD-512",
        f"""<p>Status: Ready to ship.</p>
<form method="post" action="{CONFIRM}">
    <button type="submit">Acknowledge status</button>
</form>""",
    )


def get(path, cookie, events):
    if path == ORDERS and not events:
        events.append("opened_initial_order_list")
        return orders(), 200, (("Set-Cookie", "fixture_session=initial; Path=/account; HttpOnly"),)
    if path == ORDERS and cookie == "initial" and "expired_at_order" not in events:
        return orders(), 200, ()
    if path == ORDER and cookie == "initial" and "expired_at_order" not in events:
        events.append("expired_at_order")
        return sign_in("Your session expired while opening this order."), 401, ()
    if cookie == "renewed" and "signed_in" in events:
        if path == ORDERS:
            return orders(), 200, ()
        events.append("opened_authenticated_order")
        return order(), 200, ()
    return sign_in("Sign in to reopen your order."), 401, ()


def post(path, fields, cookie, events):
    if path == LOGIN:
        credentials = {"username": "reviewer", "password": "fixture-reopen-512"}
        if fields != credentials or "expired_at_order" not in events:
            events.append("sign_in_rejected")
            return sign_in("Could not sign in with those credentials."), 401, ()
        events.append("signed_in")
        return "", 303, (
            ("Location", ORDER),
            ("Set-Cookie", "fixture_session=renewed; Path=/account; HttpOnly"),
        )
    if cookie != "renewed" or "signed_in" not in events:
        events.append("acknowledgement_rejected")
        return sign_in("Sign in to acknowledge the order status."), 401, ()
    events.append("acknowledged_order")
    return page("Acknowledged", "<p role='status'>Order ORD-512 acknowledged.</p>"), 200, ()
