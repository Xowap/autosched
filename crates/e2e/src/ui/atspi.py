"""Read and drive the Autosched window through the AT-SPI accessibility tree.

GPUI exposes every widget through AccessKit, which registers on the session's
AT-SPI bus; this script is the driver of `crates/e2e/src/ui.rs`. It talks to
that bus with `pyatspi` (libatspi) — `AT_SPI_BUS_ADDRESS` and
`DBUS_SESSION_BUS_ADDRESS` name the *private* session of a scenario, never the
user's.

Commands (each prints JSON on stdout, and a message on stderr with a non-zero
exit code when it cannot answer):

    dump <app> [max_nodes]
    find <app> <role|*> <name>
    click <app> <role|*> <name>
    wait <app> <role|*> <name> <timeout_ms>

`<app>` is matched case-insensitively against the application name as a prefix.
"""

import json
import sys
import time

import pyatspi


def fail(message):
    print(message, file=sys.stderr)
    sys.exit(1)


def application_or_none(name):
    """The application whose name starts with `name`, or `None`."""
    desktop = pyatspi.Registry.getDesktop(0)
    found = []
    for app in desktop:
        try:
            app_name = app.name or ""
        except Exception:  # noqa: BLE001 - a dead application
            continue
        if app_name.lower().startswith(name.lower()):
            found.append(app)
    if len(found) > 1:
        fail(f"{len(found)} applications match {name!r}")
    return found[0] if found else None


def application(name):
    """The application whose name starts with `name`; a failure when it is not
    registered on the accessibility bus yet."""
    app = application_or_none(name)
    if app is None:
        names = []
        for candidate in pyatspi.Registry.getDesktop(0):
            try:
                names.append(candidate.name)
            except Exception:  # noqa: BLE001
                names.append("<gone>")
        fail(f"no application named {name!r}; the desktop has {names}")
    return app


def describe(node, path):
    """One node as JSON: role, name, states, box and the actions it supports."""
    try:
        role = node.getRoleName()
    except Exception:  # noqa: BLE001
        role = "unknown"
    try:
        name = node.name or ""
    except Exception:  # noqa: BLE001
        name = ""
    try:
        description = node.description or ""
    except Exception:  # noqa: BLE001
        description = ""
    states = []
    try:
        states = [state.value_nick for state in node.getState().getStates()]
    except Exception:  # noqa: BLE001
        pass
    box = None
    try:
        extents = node.queryComponent().getExtents(pyatspi.DESKTOP_COORDS)
        box = [extents.x, extents.y, extents.width, extents.height]
    except Exception:  # noqa: BLE001
        pass
    actions = []
    try:
        action = node.queryAction()
        if action is not None:
            actions = [action.getName(index) for index in range(action.nActions)]
    except Exception:  # noqa: BLE001
        pass
    return {
        "path": path,
        "role": role,
        "name": name,
        "description": description,
        "states": states,
        "box": box,
        "actions": actions,
    }


def children_of(node, depth):
    if depth <= 0:
        return []
    try:
        return [child for child in node]
    except Exception:  # noqa: BLE001 - an application that went away
        return []


def walk(node, path, depth, out):
    out.append(describe(node, path))
    for index, child in enumerate(children_of(node, depth)):
        walk(child, f"{path}/{index}", depth - 1, out)
    return out


def nodes(app, max_depth, max_nodes):
    return walk(app, "0", max_depth, [])[:max_nodes]


def matches(node, role, name):
    described = describe(node, "0")
    if role != "*" and described["role"] != role:
        return False
    return described["name"] == name


def find_all(app, role, name, max_depth=10):
    found = []
    for path, node in enumerate_walk(app, "0", max_depth):
        if matches(node, role, name):
            found.append((path, node))
    return found


def enumerate_walk(node, path, depth):
    yield path, node
    if depth <= 0:
        return
    for index, child in enumerate(children_of(node, depth)):
        yield from enumerate_walk(child, f"{path}/{index}", depth - 1)


def unique(app, role, name):
    found = find_all(app, role, name)
    if not found:
        fail(f"no node matches role={role!r} name={name!r}")
    if len(found) > 1:
        fail(f"{len(found)} nodes match role={role!r} name={name!r}: this lookup must be unique")
    return found[0]


def command_dump(args):
    app = application(args[0])
    max_nodes = int(args[1]) if len(args) > 1 else 500
    print(json.dumps({"nodes": nodes(app, 12, max_nodes)}))


def command_find(args):
    app = application(args[0])
    _, node = unique(app, args[1], args[2])
    print(json.dumps(describe(node, "0")))


def command_click(args):
    app = application(args[0])
    path, node = unique(app, args[1], args[2])
    action = node.queryAction()
    names = [action.getName(index) for index in range(action.nActions)]
    if "click" not in names:
        fail(f"the node at {path} supports {names}, not click")
    if not action.doAction(names.index("click")):
        fail(f"the click on the node at {path} was refused")
    print(json.dumps(describe(node, path)))


def command_wait(args):
    """Wait for a node, tolerating an application that is not registered yet:
    the window exists before its widgets are on the accessibility bus."""
    deadline = time.monotonic() + int(args[3]) / 1000
    while time.monotonic() < deadline:
        app = application_or_none(args[0])
        if app is not None:
            try:
                found = find_all(app, args[1], args[2])
            except Exception:  # noqa: BLE001 - the application is going away
                found = []
            if len(found) == 1:
                path, node = found[0]
                print(json.dumps(describe(node, path)))
                return
        time.sleep(0.2)
    fail(
        f"no node matched role={args[1]!r} name={args[2]!r} within {args[3]}ms "
        f"(application {args[0]!r} registered: {application_or_none(args[0]) is not None})"
    )


COMMANDS = {
    "dump": command_dump,
    "find": command_find,
    "click": command_click,
    "wait": command_wait,
}


def main():
    if len(sys.argv) < 2 or sys.argv[1] not in COMMANDS:
        fail(__doc__)
    COMMANDS[sys.argv[1]](sys.argv[2:])


main()
