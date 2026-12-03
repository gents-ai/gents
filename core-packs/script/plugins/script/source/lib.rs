use std::cell::{Cell, RefCell};
use std::rc::Rc;

use rquickjs::promise::PromiseState;
use rquickjs::{Context, Function, Promise, Runtime};
use serde_json::{json, Value};

mod discover;
mod help;

/// Why a host call returned no answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HostError {
    /// The invocation ended (cancelled, interrupted, timed out or expired).
    Stopped,
    Failed(String),
}

pub const CANCELLED: &str = "script cancelled: the host stopped this invocation";

/// QuickJS runs its interrupt handler once per 10,000 backward jumps and
/// calls. Every this many handler runs the guest asks the host whether the
/// invocation still stands: the host can stop a guest only inside a host
/// call, so a script that never makes one would otherwise run to its
/// wall-clock limit after a cancel. A probe costs about a millisecond on the
/// host (a zero sleep waits for its timer), so a tight loop probes about
/// every 70 ms and spends about 2% of its time doing so.
pub const PROBE_EVERY: u32 = 512;

const PROBE: &str = r#"{"sleep_ms":0}"#;

/// Console lines come back beside the result, so past this many characters a
/// line is counted instead of kept: printing cannot push the result over the
/// plugin's output limit.
pub const CONSOLE_CHARS: usize = 64 * 1024;

pub(crate) const UNKNOWN_TOOL_HINT: &str = "If this was a tools.NAME call, NAME is not on this request's tool surface; use listTools(), searchTools(query), or Object.keys(tools) to see available tools.";
const REQUIRE_UNAVAILABLE_HINT: &str = "Hint: Node's require()/fs are unavailable in the script sandbox; use await tools.read({path: ...}), tools.write(...), or tools.list_files({}).";

const API: &str = r#"
const __failed = answer => Object.prototype.hasOwnProperty.call(answer, 'error');
const __ask = request => JSON.parse(__gents_host(JSON.stringify(request)));
const __discover = request => {
    const answer = JSON.parse(__gents_discover(JSON.stringify(request)));
    if (Object.prototype.hasOwnProperty.call(answer, 'protocol')) {
        const error = new Error(answer.protocol);
        error.name = 'ScriptHostProtocolMismatch';
        throw error;
    }
    if (Object.prototype.hasOwnProperty.call(answer, 'error')) {
        throw new Error(answer.error);
    }
    return answer.ok;
};
const __protocol = (operation, answer) => {
    const error = new Error(`ScriptHostProtocolMismatch: ${operation}: ${JSON.stringify(answer)}. Update the host or install the script pack version matching it.`);
    error.name = 'ScriptHostProtocolMismatch';
    return error;
};
const __enrichToolError = (toolName, message) => {
    if (typeof toolName !== 'string') return message;
    try {
        return __discover({op: 'enrich_error', name: toolName, error: message});
    } catch {
        return message;
    }
};
const __queue = [];
const invoke = request => new Promise((resolve, reject) => { __queue.push({request, resolve, reject}); });
Object.defineProperty(globalThis, '__gents_flush', {value: () => {
    if (__queue.length === 0) return false;
    const waiting = __queue.splice(0);
    const settle = (call, answer) => {
        if (__failed(answer)) {
            const message = __enrichToolError(call.request?.tool_name, String(answer.error));
            call.reject(new Error(message));
        } else {
            call.resolve(answer.result);
        }
    };
    if (waiting.length === 1) {
        settle(waiting[0], __ask(waiting[0].request));
        return true;
    }
    const answer = __ask({batch: waiting.map(call => call.request)});
    if (__failed(answer) && !String(answer.error).startsWith('expected {tool_name, arguments} or {sleep_ms}')) {
        waiting.forEach(call => call.reject(new Error(answer.error)));
    } else if (!Array.isArray(answer.results) || answer.results.length !== waiting.length) {
        const error = __protocol('batch needs one result per member', answer);
        waiting.forEach(call => call.reject(error));
    } else {
        waiting.forEach((call, index) => settle(call, answer.results[index]));
    }
    return true;
}});
const __printed = {lines: [], room: __console_chars, omitted: 0};
const __shown = value => {
    if (typeof value === 'string') return value;
    if (value instanceof Error) return `${value.name}: ${value.message}`;
    try { return JSON.stringify(value) ?? String(value); } catch { return String(value); }
};
const __print = (...values) => {
    const line = values.map(__shown).join(' ');
    if (__printed.omitted > 0 || line.length > __printed.room) return void __printed.omitted++;
    __printed.lines.push(line);
    __printed.room -= line.length;
};
const console = Object.freeze({log: __print, info: __print, debug: __print, warn: __print, error: __print, dir: __print, table: __print, trace: __print});
Object.defineProperty(globalThis, '__gents_console', {value: () => __printed.omitted === 0
    ? __printed.lines
    : [...__printed.lines, `(${__printed.omitted} more console lines omitted)`]});
const sleep = async milliseconds => {
    if (!Number.isSafeInteger(milliseconds) || milliseconds < 0)
        throw new TypeError('sleep expects a nonnegative integer number of milliseconds');
    return invoke({sleep_ms: milliseconds});
};
let __last_missing_tool = null;
let __last_missing_member = null;
Object.defineProperty(globalThis, '__gents_last_missing', {value: () => JSON.stringify({
    tool: __last_missing_tool,
    member: __last_missing_member,
})});
const __PROTO_PROPS = new Set([
    'toString', 'valueOf', 'toLocaleString',
    'constructor', 'prototype', '__proto__',
    'hasOwnProperty', 'isPrototypeOf', 'propertyIsEnumerable',
]);
const __TOOL_META_KEYS = ['name', 'description', 'parameters', 'signature', 'example'];
const __RESERVED_PROPS = new Set([...__TOOL_META_KEYS, 'then', 'toJSON', ...__PROTO_PROPS]);
const __isPrimitive = arg => {
    const kind = typeof arg;
    return kind === 'string' || kind === 'number' || kind === 'boolean';
};
const __isPrimitiveArray = arr => {
    if (!Array.isArray(arr)) return false;
    for (let i = 0; i < arr.length; i++) {
        if (!(i in arr) || !__isPrimitive(arr[i])) return false;
    }
    return true;
};
const __KEBAB_SUBCOMMAND_TOOLS = new Set(['config', 'db']);
const __normalizeChainSegment = (toolName, prop, declaredSubs) => {
    if (Array.isArray(declaredSubs) && declaredSubs.includes(prop)) return prop;
    let kebab = null;
    if (/^[a-z][a-z0-9]*(?:[A-Z][a-z0-9]*)+$/.test(prop)) {
        kebab = prop.replace(/([a-z0-9])([A-Z])/g, '$1-$2').toLowerCase();
    } else if (/^[a-z][a-z0-9]*(?:_[a-z0-9]+)+$/.test(prop)) {
        kebab = prop.replace(/_/g, '-');
    }
    if (kebab === null) return prop;
    if (__KEBAB_SUBCOMMAND_TOOLS.has(toolName) || (Array.isArray(declaredSubs) && declaredSubs.includes(kebab))) {
        return kebab;
    }
    return prop;
};
const __stripDuplicatePrefix = (toolName, items, prefix) => {
    const strs = items.map(String);
    if (
        prefix.length > 0
        && strs.length >= prefix.length
        && prefix.every((seg, idx) => strs[idx] === seg || __normalizeChainSegment(toolName, strs[idx]) === seg)
    ) {
        return strs.slice(prefix.length);
    }
    return strs;
};
const listTools = __tools_enabled ? (filter) => {
    if (filter !== undefined && filter !== null && typeof filter !== 'string')
        throw new TypeError('listTools expects an optional string filter');
    return __discover({op: 'list', filter: filter ?? null});
} : undefined;
const searchTools = __tools_enabled ? (query, limit = 8) => {
    if (typeof query !== 'string')
        throw new TypeError('searchTools expects a string query');
    if (!Number.isSafeInteger(limit) || limit <= 0)
        throw new TypeError('searchTools expects limit as a positive integer');
    return __discover({op: 'search', query, limit});
} : undefined;
const describeTool = __tools_enabled ? (name) => {
    if (typeof name !== 'string' || name.trim() === '')
        throw new TypeError('describeTool expects a non-empty tool name string');
    return __discover({op: 'describe_tool', name});
} : undefined;
const __DISCOVERY_HELPERS = Object.assign(Object.create(null), {listTools, searchTools, describeTool});
const tools = __tools_enabled ? (() => {
    let names;
    const surfaceNames = () => names ??= __discover({op: 'names'});
    const known = name => typeof name === 'string' && name !== 'then' && surfaceNames().includes(name);
    const callable = new Map();
    const tool = name => {
        if (!callable.has(name)) {
            let definition;
            const describe = () => definition ??= __discover({op: 'describe_one', name});
            const metaValue = (prop, displayName) => {
                if (prop === 'name') return displayName;
                if (prop === 'description') return describe().description;
                if (prop === 'parameters') return describe().parameters;
                if (prop === 'signature') return describe().signature;
                if (prop === 'example') return describe().example;
                return undefined;
            };
            const describeHint = () => {
                try {
                    const info = describe();
                    return `; expected ${info.signature} | Example: ${info.example}`;
                } catch (err) {
                    if (err?.name === 'ScriptHostProtocolMismatch') throw err;
                    return '';
                }
            };
            const buildCommandPayload = (argv, options) => {
                if (options === undefined) return {argv};
                const schemaProps = (describe().parameters && describe().parameters.properties) || {};
                const payload = {argv};
                const nestedOpts = {};
                for (const [k, v] of Object.entries(options)) {
                    if (k === 'argv') continue;
                    if (k === 'options' && v && typeof v === 'object' && !Array.isArray(v)) {
                        Object.assign(nestedOpts, v);
                    } else if (Object.prototype.hasOwnProperty.call(schemaProps, k)) {
                        payload[k] = v;
                    } else {
                        nestedOpts[k] = v;
                    }
                }
                if (Object.keys(nestedOpts).length > 0) payload.options = nestedOpts;
                return payload;
            };
            const call = async (...callArgs) => {
                __last_missing_tool = null;
                __last_missing_member = null;
                if (callArgs.length === 0 || (callArgs.length === 1 && callArgs[0] === undefined)) {
                    return invoke({tool_name: name, arguments: {}});
                }
                const args = callArgs[0];
                if (Array.isArray(args)) {
                    let isCommand = false;
                    try {
                        isCommand = Boolean(describe().command);
                    } catch (err) {
                        if (err?.name === 'ScriptHostProtocolMismatch') throw err;
                    }
                    if (isCommand) {
                        const hasNoOptions = callArgs.length === 1 || (callArgs.length === 2 && callArgs[1] === undefined);
                        const hasValidOptions = callArgs.length === 2
                            && callArgs[1] !== null
                            && typeof callArgs[1] === 'object'
                            && !Array.isArray(callArgs[1]);
                        if (__isPrimitiveArray(args) && (hasNoOptions || hasValidOptions)) {
                            return invoke({
                                tool_name: name,
                                arguments: buildCommandPayload(args.map(String), hasValidOptions ? callArgs[1] : undefined),
                            });
                        }
                        throw new TypeError(`tools.${name} array form expects an array of primitive arguments and an optional options object${describeHint()}`);
                    }
                } else if (args !== null && typeof args === 'object') {
                    if (callArgs.length === 1 || (callArgs.length === 2 && callArgs[1] === undefined)) {
                        return invoke({tool_name: name, arguments: args});
                    }
                    throw new TypeError(`a tool call accepts a single arguments object (got ${callArgs.length} arguments)${describeHint()}`);
                }
                throw new TypeError(`a tool call expects an object of arguments${describeHint()}`);
            };
            const makeChain = prefix => {
                const displayName = `${name}.${prefix.join('.')}`;
                const step = async (...args) => {
                    const argv = prefix.slice();
                    let hasPositional = false;
                    let options;
                    for (let i = 0; i < args.length; i++) {
                        const arg = args[i];
                        if (arg === undefined && i === args.length - 1) continue;
                        if (__isPrimitive(arg)) {
                            argv.push(String(arg));
                            hasPositional = true;
                        } else if (__isPrimitiveArray(arg)) {
                            const items = !hasPositional
                                ? __stripDuplicatePrefix(name, arg, prefix)
                                : arg.map(String);
                            for (const item of items) argv.push(item);
                            hasPositional = true;
                        } else if (i === args.length - 1 && arg !== null && typeof arg === 'object' && !Array.isArray(arg)) {
                            options = arg;
                        } else {
                            throw new TypeError(`tools.${displayName} expects leading primitive arguments and an optional trailing options object${describeHint()}`);
                        }
                    }
                    if (options !== undefined && !hasPositional && __isPrimitiveArray(options.argv)) {
                        for (const item of __stripDuplicatePrefix(name, options.argv, prefix)) {
                            argv.push(item);
                        }
                    }
                    return call(buildCommandPayload(argv, options));
                };
                return new Proxy(step, {
                    get(target, prop) {
                        if (typeof prop === 'symbol') return Reflect.get(target, prop);
                        if (prop === 'then' || prop === 'toJSON') return undefined;
                        if (prop === 'toString') return () => `[tool ${displayName}]`;
                        if (prop === 'valueOf') return () => target;
                        if (__PROTO_PROPS.has(prop)) return Reflect.get(target, prop);
                        if (__TOOL_META_KEYS.includes(prop)) return metaValue(prop, displayName);
                        const nextSegment = prefix.length > 1 && prefix.includes('help')
                            ? prop
                            : __normalizeChainSegment(name, prop);
                        return makeChain([...prefix, nextSegment]);
                    },
                    has(target, prop) {
                        return __TOOL_META_KEYS.includes(prop) || Reflect.has(target, prop);
                    },
                    ownKeys() {
                        return __TOOL_META_KEYS.slice();
                    },
                    getOwnPropertyDescriptor(target, prop) {
                        if (__TOOL_META_KEYS.includes(prop)) {
                            return {value: metaValue(prop, displayName), enumerable: true, configurable: true, writable: false};
                        }
                        return Reflect.getOwnPropertyDescriptor(target, prop);
                    },
                });
            };
            const rootKeys = () => {
                const keys = __TOOL_META_KEYS.slice();
                const info = describe();
                if (info.command && Array.isArray(info.subcommands)) {
                    for (const sub of info.subcommands) {
                        if (!keys.includes(sub) && !__RESERVED_PROPS.has(sub)) keys.push(sub);
                    }
                }
                return keys;
            };
            const proxy = new Proxy(call, {
                get(target, prop) {
                    if (typeof prop === 'symbol') return Reflect.get(target, prop);
                    if (prop === 'then' || prop === 'toJSON') return undefined;
                    if (prop === 'toString') return () => `[tool ${name}]`;
                    if (prop === 'valueOf') return () => target;
                    if (__PROTO_PROPS.has(prop)) return Reflect.get(target, prop);
                    if (__TOOL_META_KEYS.includes(prop)) return metaValue(prop, name);
                    const info = describe();
                    if (info.command) return makeChain([__normalizeChainSegment(name, prop, info.subcommands)]);
                    const found = Reflect.get(target, prop);
                    if (found === undefined && typeof prop === 'string' && !__RESERVED_PROPS.has(prop)) {
                        __last_missing_member = [name, prop];
                        __last_missing_tool = null;
                    }
                    return found;
                },
                has(target, prop) {
                    if (__TOOL_META_KEYS.includes(prop)) return true;
                    const info = describe();
                    if (info.command && Array.isArray(info.subcommands) && info.subcommands.includes(prop)) return true;
                    return Reflect.has(target, prop);
                },
                ownKeys() {
                    return rootKeys();
                },
                getOwnPropertyDescriptor(target, prop) {
                    if (__TOOL_META_KEYS.includes(prop)) {
                        return {value: metaValue(prop, name), enumerable: true, configurable: true, writable: false};
                    }
                    const info = describe();
                    if (info.command && Array.isArray(info.subcommands) && info.subcommands.includes(prop)) {
                        return {value: makeChain([prop]), enumerable: true, configurable: true, writable: false};
                    }
                    return Reflect.getOwnPropertyDescriptor(target, prop);
                },
            });
            callable.set(name, proxy);
        }
        return callable.get(name);
    };
    return new Proxy(Object.create(null), {
        get: (_, name) => {
            if (known(name)) {
                __last_missing_tool = null;
                __last_missing_member = null;
                return tool(name);
            }
            if (typeof name === 'string' && Object.prototype.hasOwnProperty.call(__DISCOVERY_HELPERS, name)) {
                __last_missing_tool = null;
                __last_missing_member = null;
                return __DISCOVERY_HELPERS[name];
            }
            if (typeof name === 'string' && !__RESERVED_PROPS.has(name)) {
                __last_missing_tool = name;
                __last_missing_member = null;
            }
            return undefined;
        },
        has: (_, name) => known(name),
        ownKeys: () => surfaceNames().slice(),
        getOwnPropertyDescriptor: (_, name) => known(name)
            ? {value: tool(name), enumerable: true, configurable: true, writable: false} : undefined,
    });
})() : undefined;
const __tool = name => {
    if (tools !== undefined && name in tools) return tools[name];
    throw new Error(`wait needs tools.${name}, which this request does not grant; Object.keys(tools) lists the tools it does`);
};
const wait = async (run, {timeout_ms = 60000} = {}) => {
    if (run !== null && typeof run === 'object' && run.ok === false) {
        const detail = typeof run.message === 'string' && run.message.trim() !== ''
            ? run.message
            : typeof run.error === 'string' && run.error.trim() !== ''
                ? run.error
                : typeof run.code === 'string' && run.code.trim() !== ''
                    ? run.code
                    : 'the run was refused (ok: false)';
        const next = run.next_call !== undefined && run.next_call !== null
            ? `; next_call: ${typeof run.next_call === 'string' ? run.next_call : JSON.stringify(run.next_call)}`
            : '';
        throw new Error(`${detail}${next}`);
    }
    if (run === null || typeof run !== 'object' || (typeof run.session_id !== 'string' && typeof run.tool_call_id !== 'string'))
        throw new TypeError('wait takes the receipt that agent new, agent message, config task run or process spawn returned');
    if (!Number.isSafeInteger(timeout_ms) || timeout_ms < 0)
        throw new TypeError('wait expects timeout_ms as a nonnegative integer number of milliseconds');
    if (typeof run.session_id !== 'string')
        return __tool('process')({argv: ['wait', run.tool_call_id], options: {timeout_secs: Math.max(1, Math.ceil(timeout_ms / 1000))}});
    const agent = __tool('agent');
    const readOptions = run.request_id != null ? {view: 'last', request_id: run.request_id} : {view: 'last'};
    const later = run.request_id != null
        ? `agent({argv: ["read", ${JSON.stringify(run.session_id)}], options: {view: "last", request_id: ${JSON.stringify(run.request_id)}}})`
        : `agent({argv: ["read", ${JSON.stringify(run.session_id)}], options: {view: "last"}})`;
    let waited = 0;
    for (let pause = 500; ; pause = Math.min(pause * 2, 10000)) {
        const seen = await agent({argv: ['read', run.session_id], options: readOptions});
        const request = seen.request ?? {};
        if (request.terminalized_at && (run.request_id == null || request.request_id === run.request_id)) {
            const message = seen.messages?.items?.[0] ?? {};
            let reply = message.text ?? null;
            try { reply = JSON.parse(reply); } catch {}
            return {reply, reply_truncated: message.text_truncated === true, ...request, session_id: run.session_id};
        }
        const state = request.lifecycle_state ?? 'not started';
        const step = Math.min(pause, timeout_ms - waited);
        if (step <= 0)
            throw new Error(`the run is still ${state} after ${timeout_ms} ms; call wait again with a larger timeout_ms, or return and read it later with ${later}`);
        try { await sleep(step); }
        catch (error) { throw new Error(`${error.message}; the run is still ${state}: return and read it later with ${later}`); }
        waited += step;
    }
};
const input = __input;
"#;

fn dispatch_discover<F>(
    raw: &str,
    catalog: &mut discover::Catalog,
    host: &F,
    stopped: &Cell<bool>,
) -> Value
where
    F: Fn(String) -> Result<String, HostError>,
{
    let req: Value = match serde_json::from_str(raw) {
        Ok(value) => value,
        Err(error) => return json!({"error": format!("invalid discover request: {error}")}),
    };
    let outcome = match req["op"].as_str() {
        Some("names") => catalog.names(host).map(Value::from),
        Some("describe_one") => match req["name"].as_str() {
            Some(name) => catalog
                .describe_one(name, host)
                .map(|def| discover::describe_one_payload(&def)),
            None => Err(discover::DiscoverError::Failed(
                "describe_one requires name".to_owned(),
            )),
        },
        Some("list") => catalog.list_tools(req["filter"].as_str(), host),
        Some("search") => match req["query"].as_str() {
            Some(query) => {
                let limit = req["limit"]
                    .as_u64()
                    .and_then(|n| usize::try_from(n).ok())
                    .unwrap_or(discover::DEFAULT_SEARCH_LIMIT);
                catalog.search_tools(query, limit, host)
            }
            None => Err(discover::DiscoverError::Failed(
                "search requires query".to_owned(),
            )),
        },
        Some("describe_tool") => match req["name"].as_str() {
            Some(name) => catalog.describe_tool(name, host),
            None => Err(discover::DiscoverError::Failed(
                "describe_tool requires name".to_owned(),
            )),
        },
        Some("enrich_error") => {
            let name = req["name"].as_str().unwrap_or("");
            let error = req["error"].as_str().unwrap_or("");
            if !discover::looks_like_arg_error(error) {
                Ok(Value::String(error.to_owned()))
            } else {
                let def = match catalog.cached_def(name).cloned() {
                    Some(def) => Some(def),
                    None => match catalog.describe_one(name, host) {
                        Ok(def) => Some(def),
                        Err(discover::DiscoverError::Stopped) => {
                            stopped.set(true);
                            return json!({"error": CANCELLED});
                        }
                        Err(_) => None,
                    },
                };
                Ok(Value::String(discover::enrich_tool_error(
                    name,
                    error,
                    def.as_ref(),
                )))
            }
        }
        other => Err(discover::DiscoverError::Failed(format!(
            "unknown discover op {other:?}"
        ))),
    };
    match outcome {
        Ok(value) => json!({"ok": value}),
        Err(discover::DiscoverError::Stopped) => {
            stopped.set(true);
            json!({"error": CANCELLED})
        }
        Err(discover::DiscoverError::Protocol(message)) => json!({"protocol": message}),
        Err(discover::DiscoverError::Failed(message)) => json!({"error": message}),
    }
}

/// Afterburner's bundled interpreter exposes a fixed host-function set.
/// This guest embeds QuickJS so its JavaScript can call the generic Gents import.
pub fn run<F>(request: &Value, host: F) -> Result<Value, String>
where
    F: Fn(String) -> Result<String, HostError> + 'static,
{
    if let Some(topic) = request["help"].as_str() {
        return help::answer(topic);
    }
    let enabled = request["tool_calls"] == true && request["with_tools"] != false;
    if let Some(discover_val) = request.get("discover").filter(|v| !v.is_null()) {
        let query = discover_val.as_str().ok_or(
            r#"discover must be a string: "list", "list <filter>", "search <query>", or "describe <name>""#,
        )?;
        return discover::answer(query, enabled, &host);
    }
    let source = request["script"]
        .as_str()
        .ok_or(r#"script must be a JavaScript string; {"help": "topics"} lists the help topics"#)?;
    let runtime = Runtime::new().map_err(|e| e.to_string())?;
    let host = Rc::new(host);
    let catalog = Rc::new(RefCell::new(discover::Catalog::default()));
    let stopped = Rc::new(Cell::new(false));
    let (probe, probe_stopped) = (host.clone(), stopped.clone());
    let mut checks = 0;
    runtime.set_interrupt_handler(Some(Box::new(move || {
        checks += 1;
        if !probe_stopped.get() && checks % PROBE_EVERY == 0 {
            probe_stopped.set(probe(PROBE.into()) == Err(HostError::Stopped));
        }
        probe_stopped.get()
    })));
    let context = Context::full(&runtime).map_err(|e| e.to_string())?;
    context.with(|ctx| {
        let (call_host, call_stopped) = (host.clone(), stopped.clone());
        let host_fn = Function::new(ctx.clone(), move |request: String| {
            call_host(request).unwrap_or_else(|error| {
                let error = match error {
                    HostError::Stopped => {
                        call_stopped.set(true);
                        CANCELLED.into()
                    }
                    HostError::Failed(error) => error,
                };
                json!({"error": error}).to_string()
            })
        })
        .map_err(|e| e.to_string())?;
        ctx.globals()
            .set("__gents_host", host_fn)
            .map_err(|e| e.to_string())?;

        let (disc_host, disc_catalog, disc_stopped) =
            (host.clone(), catalog.clone(), stopped.clone());
        let discover_fn = Function::new(ctx.clone(), move |request: String| {
            dispatch_discover(
                &request,
                &mut disc_catalog.borrow_mut(),
                &*disc_host,
                &disc_stopped,
            )
            .to_string()
        })
        .map_err(|e| e.to_string())?;
        ctx.globals()
            .set("__gents_discover", discover_fn)
            .map_err(|e| e.to_string())?;

        ctx.globals()
            .set("__tools_enabled", enabled)
            .map_err(|e| e.to_string())?;
        ctx.globals()
            .set("__console_chars", CONSOLE_CHARS)
            .map_err(|e| e.to_string())?;
        let input = ctx
            .json_parse(request.get("input").unwrap_or(&Value::Null).to_string())
            .map_err(|e| e.to_string())?;
        ctx.globals()
            .set("__input", input)
            .map_err(|e| e.to_string())?;
        let program = format!("(async () => {{ {API}\nreturn await (async () => {{\n{source}\n}})(); }})().then(value => {{ const encoded = JSON.stringify(value) ?? 'null'; const console = __gents_console(); return console.length === 0 ? encoded : `{{\"result\":${{encoded}},\"console\":${{JSON.stringify(console)}}}}`; }})");
        let printed = || -> Vec<String> {
            ctx.globals()
                .get::<_, Function>("__gents_console")
                .and_then(|printed| printed.call(()))
                .unwrap_or_default()
        };
        let last_missing = || -> (Option<String>, Option<(String, String)>) {
            let raw: Option<String> = ctx
                .globals()
                .get::<_, Function>("__gents_last_missing")
                .and_then(|f| f.call(()))
                .ok();
            let Some(raw) = raw else {
                return (None, None);
            };
            let Ok(parsed) = serde_json::from_str::<Value>(&raw) else {
                return (None, None);
            };
            let tool = parsed["tool"].as_str().map(str::to_owned);
            let member = parsed["member"].as_array().and_then(|pair| {
                Some((
                    pair.first()?.as_str()?.to_owned(),
                    pair.get(1)?.as_str()?.to_owned(),
                ))
            });
            (tool, member)
        };
        // Host calls made while the job queue drains wait in the guest and go
        // to the host together once it is empty, so calls a script starts
        // before awaiting any of them reach the host as one batch.
        let flush = || -> rquickjs::Result<bool> {
            ctx.globals().get::<_, Function>("__gents_flush")?.call(())
        };
        let evaluate = || -> rquickjs::Result<String> {
            let promise: Promise = ctx.eval(program)?;
            // A script can catch the failed call and the interruption of a
            // function it awaited, so a stop is checked between jobs too.
            while !stopped.get() {
                if promise.state() != PromiseState::Pending {
                    flush()?;
                    if stopped.get() {
                        break;
                    }
                    return promise.result().unwrap_or(Err(rquickjs::Error::WouldBlock));
                }
                if !ctx.execute_pending_job() && !flush()? {
                    break;
                }
            }
            Err(rquickjs::Error::WouldBlock)
        };
        let output = evaluate().map_err(|error| {
            if stopped.get() {
                return CANCELLED.into();
            }
            let mut text = error.to_string();
            let mut hint = None;
            if error.is_exception() {
                let exception = ctx.catch();
                if let Some(object) = exception.as_object() {
                    let message = object
                        .get::<_, String>("message")
                        .unwrap_or_else(|_| error.to_string());
                    let stack = object.get::<_, String>("stack").unwrap_or_default();
                    if enabled && message == "not a function" {
                        let (missing_tool, missing_member) = last_missing();
                        let member_ref = missing_member
                            .as_ref()
                            .map(|(t, p)| (t.as_str(), p.as_str()));
                        hint = Some(catalog.borrow_mut().unknown_call_hint_with_host(
                            missing_tool.as_deref(),
                            member_ref,
                            &*host,
                        ));
                    } else if message.contains("require is not defined")
                        || message.contains("'require' is not defined")
                    {
                        hint = Some(REQUIRE_UNAVAILABLE_HINT.to_owned());
                    } else if enabled {
                        hint = kebab_dot_chain_hint(source, &message);
                    }
                    text = format!("{message}\n{stack}");
                }
            }
            let printed = printed();
            if !printed.is_empty() {
                text = format!("{text}\nconsole:\n{}", printed.join("\n"));
            }
            match hint {
                Some(hint) => format!("{text}\n{hint}"),
                None => text,
            }
        })?;
        serde_json::from_str(&output).map_err(|e| e.to_string())
    })
}

fn undefined_identifier(message: &str) -> Option<&str> {
    let prefix = message.strip_suffix(" is not defined")?;
    let trimmed = prefix
        .strip_prefix('\'')
        .and_then(|s| s.strip_suffix('\''))
        .unwrap_or(prefix);
    (!trimmed.is_empty() && trimmed.bytes().all(is_ident_char)).then_some(trimmed)
}

fn is_ident_char(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'$'
}

fn is_ident_start(byte: u8) -> bool {
    byte.is_ascii_alphabetic() || byte == b'_' || byte == b'$'
}

fn strip_js_strings_and_comments(source: &str) -> String {
    let bytes = source.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'/' if bytes.get(i + 1) == Some(&b'/') => {
                out.push(b' ');
                i += 2;
                while i < bytes.len() && bytes[i] != b'\n' {
                    out.push(b' ');
                    i += 1;
                }
            }
            b'/' if bytes.get(i + 1) == Some(&b'*') => {
                out.push(b' ');
                i += 2;
                while i + 1 < bytes.len() && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                    out.push(b' ');
                    i += 1;
                }
                if i + 1 < bytes.len() {
                    out.extend_from_slice(b"  ");
                    i += 2;
                }
            }
            quote @ (b'\'' | b'"') => {
                out.push(b' ');
                i += 1;
                while i < bytes.len() {
                    if bytes[i] == b'\\' && i + 1 < bytes.len() {
                        out.extend_from_slice(b"  ");
                        i += 2;
                        continue;
                    }
                    let done = bytes[i] == quote;
                    out.push(b' ');
                    i += 1;
                    if done {
                        break;
                    }
                }
            }
            byte => {
                out.push(byte);
                i += 1;
            }
        }
    }
    String::from_utf8(out).unwrap_or_default()
}

fn kebab_to_camel(kebab: &str) -> String {
    let mut out = String::with_capacity(kebab.len());
    let mut upper = false;
    for ch in kebab.chars() {
        if ch == '-' {
            upper = true;
        } else if upper {
            out.push(ch.to_ascii_uppercase());
            upper = false;
        } else {
            out.push(ch);
        }
    }
    out
}

fn kebab_dot_chain_hint(source: &str, message: &str) -> Option<String> {
    let ident = undefined_identifier(message)?;
    let cleaned = strip_js_strings_and_comments(source);
    let bytes = cleaned.as_bytes();
    let needle = format!("-{ident}");
    let mut search_from = 0;
    while let Some(rel) = cleaned[search_from..].find(&needle) {
        let hyphen_pos = search_from + rel;
        let ident_end = hyphen_pos + needle.len();
        search_from = hyphen_pos + 1;
        if bytes.get(ident_end).is_some_and(|&b| is_ident_char(b)) {
            continue;
        }
        let mut left_start = hyphen_pos;
        while left_start > 0 && is_ident_char(bytes[left_start - 1]) {
            left_start -= 1;
        }
        if left_start == hyphen_pos || !is_ident_start(bytes[left_start]) {
            continue;
        }
        if left_start == 0 || bytes[left_start - 1] != b'.' {
            continue;
        }
        let dot_pos = left_start - 1;
        let mut base_start = dot_pos;
        while base_start > 0
            && (is_ident_char(bytes[base_start - 1]) || bytes[base_start - 1] == b'.')
        {
            base_start -= 1;
        }
        let base = &cleaned[base_start..dot_pos];
        if base.is_empty()
            || base.starts_with('.')
            || base.ends_with('.')
            || base.contains("..")
            || !is_ident_start(base.as_bytes()[0])
        {
            continue;
        }
        if base != "tools" && !base.starts_with("tools.") {
            continue;
        }
        let mut kebab_end = ident_end;
        while bytes.get(kebab_end) == Some(&b'-') {
            let seg_start = kebab_end + 1;
            let mut seg_end = seg_start;
            while seg_end < bytes.len() && is_ident_char(bytes[seg_end]) {
                seg_end += 1;
            }
            if seg_end == seg_start {
                break;
            }
            kebab_end = seg_end;
        }
        let left = &cleaned[left_start..hyphen_pos];
        let kebab = &cleaned[left_start..kebab_end];
        let supports_camel = base == "tools.config"
            || base.starts_with("tools.config.")
            || base == "tools.db"
            || base.starts_with("tools.db.");
        if supports_camel {
            let camel = kebab_to_camel(kebab);
            return Some(format!(
                "Hint: JavaScript parses '{base}.{kebab}' as subtraction ({base}.{left} - {ident}). Use bracket syntax {base}[\"{kebab}\"] or camelCase {base}.{camel} instead."
            ));
        }
        return Some(format!(
            "Hint: JavaScript parses '{base}.{kebab}' as subtraction ({base}.{left} - {ident}). Use bracket syntax {base}[\"{kebab}\"] instead."
        ));
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::cell::RefCell;

    #[test]
    fn scratch_computation_needs_no_host() {
        assert_eq!(
            run(
                &json!({"script": "return input.reduce((a,b) => a+b, 0)", "input": [1,2,3]}),
                |_| panic!("unexpected host call")
            )
            .unwrap(),
            6
        );
    }

    #[test]
    fn script_errors_report_the_message() {
        for (script, message) in [
            ("throw new Error('specific failure')", "specific failure"),
            ("return (", "unexpected"),
        ] {
            let error = run(&json!({"script": script}), |_| {
                panic!("unexpected host call")
            })
            .unwrap_err();
            assert!(error.to_lowercase().contains(message), "{error}");
        }
    }

    type Calls = Rc<RefCell<Vec<Value>>>;

    /// A host whose surface is `names`. It answers `describe` and `describe_all`
    /// itself, records every other request as sent, and answers each call, alone
    /// or as a member of a batch, with `answer`.
    fn surface(
        names: &'static [&'static str],
        answer: impl Fn(&Value, usize) -> Value + 'static,
    ) -> (Calls, impl Fn(String) -> Result<String, HostError>) {
        let defs: Vec<Value> = names
            .iter()
            .map(|name| {
                json!({
                    "name": name,
                    "description": format!("describes {name}"),
                    "parameters": {"type": "object"},
                })
            })
            .collect();
        rich_surface(defs, answer)
    }

    fn rich_surface(
        defs: Vec<Value>,
        answer: impl Fn(&Value, usize) -> Value + 'static,
    ) -> (Calls, impl Fn(String) -> Result<String, HostError>) {
        let calls = Calls::default();
        let seen = calls.clone();
        (calls, move |request| {
            let request: Value = serde_json::from_str(&request).unwrap();
            let answered = if request.get("describe_all") == Some(&Value::Bool(true)) {
                let mut sorted = defs.clone();
                sorted.sort_by(|a, b| a["name"].as_str().cmp(&b["name"].as_str()));
                json!({"result": sorted})
            } else {
                match request.get("describe") {
                    Some(Value::Null) => {
                        let names: Vec<&str> =
                            defs.iter().map(|d| d["name"].as_str().unwrap()).collect();
                        json!({"result": names})
                    }
                    Some(name) => {
                        let target = name.as_str().unwrap();
                        match defs.iter().find(|d| d["name"].as_str() == Some(target)) {
                            Some(def) => json!({"result": def}),
                            None => {
                                json!({"error": format!("tool '{target}' is not in this request's granted tool surface")})
                            }
                        }
                    }
                    None => {
                        let before = seen.borrow().len();
                        seen.borrow_mut().push(request.clone());
                        match request.get("batch").and_then(Value::as_array) {
                            Some(members) => json!({"results": members
                                .iter()
                                .map(|member| answer(member, before))
                                .collect::<Vec<_>>()}),
                            None => answer(&request, before),
                        }
                    }
                }
            };
            Ok(answered.to_string())
        })
    }

    #[test]
    fn locals_survive_awaits_and_tools_are_opt_in() {
        let (calls, host) = surface(&["add"], |_, _| json!({"result": 2}));
        let result = run(&json!({"tool_calls": true, "script": "let n=7; for(let i=0;i<3;i++) n += await tools.add({i}); return n;"}), host).unwrap();
        assert_eq!(result, 13);
        assert_eq!(
            *calls.borrow(),
            [0, 1, 2].map(|i| json!({"tool_name": "add", "arguments": {"i": i}}))
        );
        for request in [
            json!({"script": "return [typeof tools, typeof listTools, typeof searchTools, typeof describeTool]"}),
            json!({"tool_calls": true, "with_tools": false, "script": "return [typeof tools, typeof listTools, typeof searchTools, typeof describeTool]"}),
        ] {
            assert_eq!(
                run(&request, |_| panic!("unexpected host call")).unwrap(),
                json!(["undefined", "undefined", "undefined", "undefined"])
            );
        }
    }

    #[test]
    fn errors_are_catchable_and_sleep_uses_the_host() {
        let (calls, host) = surface(&["refused"], |request, _| {
            if request.get("sleep_ms").is_some() {
                json!({"result": null})
            } else {
                json!({"error": "denied"})
            }
        });
        let result = run(&json!({"tool_calls": true, "script": "try { await tools.refused({}); } catch(e) { await sleep(1); return e.message; }"}), host).unwrap();
        assert_eq!(result, "denied");
        assert_eq!(calls.borrow()[1], json!({"sleep_ms": 1}));
    }

    #[test]
    fn one_script_waits_for_a_condition_then_applies_a_bulk_change() {
        let (calls, host) = surface(&["query", "write"], |request, before| {
            let result = if request["tool_name"] == "query" {
                json!({"ready": before > 1})
            } else {
                Value::Null
            };
            json!({"result": result})
        });
        let answer = run(
            &json!({"tool_calls": true, "script": r#"
            while (!(await tools.query({})).ready) await sleep(1);
            for (const path of ['a', 'b', 'c']) await tools.write({path, content: 'done'});
            return {changed: 3};
        "#}),
            host,
        )
        .unwrap();
        assert_eq!(answer, json!({"changed": 3}));
        let calls = calls.borrow();
        assert_eq!(calls.len(), 6);
        assert_eq!(calls[1], json!({"sleep_ms": 1}));
        assert_eq!(calls[5]["arguments"]["path"], "c");
    }

    #[test]
    fn calls_started_together_reach_the_host_as_one_batch() {
        let (calls, host) = surface(&["read", "write"], |request, _| {
            match request["arguments"]["path"].as_str() {
                Some("missing") => json!({"error": "no such file"}),
                Some(path) => json!({"result": format!("contents of {path}")}),
                None => json!({"result": null}),
            }
        });
        let answer = run(
            &json!({"tool_calls": true, "script": r#"
            const [a, b] = await Promise.all(['a', 'b'].map(path => tools.read({path})));
            const settled = await Promise.allSettled([tools.read({path: 'missing'}), tools.read({path: 'c'}), sleep(5)]);
            const alone = await tools.read({path: 'd'});
            return {a, b, alone, settled: settled.map(s => s.status === 'fulfilled' ? s.value : s.reason.message)};
        "#}),
            host,
        )
        .unwrap();
        assert_eq!(
            answer,
            json!({"a": "contents of a", "b": "contents of b", "alone": "contents of d",
                "settled": ["no such file", "contents of c", null]})
        );
        let read = |path: &str| json!({"tool_name": "read", "arguments": {"path": path}});
        assert_eq!(
            *calls.borrow(),
            [
                json!({"batch": [read("a"), read("b")]}),
                json!({"batch": [read("missing"), read("c"), {"sleep_ms": 5}]}),
                read("d"),
            ]
        );
    }

    #[test]
    fn an_old_host_or_malformed_batch_fails_with_a_named_protocol_error() {
        let error = run(
            &json!({"tool_calls": true, "script": "return Object.keys(tools);"}),
            |_| Ok(json!({"error": "expected {tool_name, arguments} or {sleep_ms}"}).to_string()),
        )
        .unwrap_err();
        assert!(
            error.contains("ScriptHostProtocolMismatch: describe"),
            "{error}"
        );
        for reply in [
            json!({"error": "expected {tool_name, arguments} or {sleep_ms}"}),
            json!({"results": []}),
        ] {
            let error = run(
                &json!({"script": "await Promise.all([sleep(0), sleep(0)]);"}),
                move |_| Ok(reply.to_string()),
            )
            .unwrap_err();
            assert!(
                error.contains("ScriptHostProtocolMismatch: batch"),
                "{error}"
            );
        }
    }

    #[test]
    fn a_batch_host_error_preserves_the_hosts_own_diagnostic() {
        let error = run(
            &json!({"script": "await Promise.all([sleep(0), sleep(0)]);"}),
            |_| Ok(json!({"error": "TOO_LARGE: host request exceeds 1 MiB"}).to_string()),
        )
        .unwrap_err();
        assert!(error.contains("TOO_LARGE"), "{error}");
        assert!(!error.contains("ScriptHostProtocolMismatch"), "{error}");
    }

    #[test]
    fn a_call_the_script_never_awaits_still_reaches_the_host() {
        for script in [
            "tools.write({path: 'a'}); return 1;",
            "tools.write({path: 'a'}); throw new Error('after the call');",
        ] {
            let (calls, host) = surface(&["write"], |_, _| json!({"result": null}));
            let outcome = run(&json!({"tool_calls": true, "script": script}), host);
            assert_eq!(
                *calls.borrow(),
                [json!({"tool_name": "write", "arguments": {"path": "a"}})],
                "{script}"
            );
            match outcome {
                Ok(value) => assert_eq!(value, 1, "{script}"),
                Err(error) => assert!(error.contains("after the call"), "{error}"),
            }
        }
    }

    #[test]
    fn the_surface_is_listed_and_described_without_spending_a_call() {
        let (calls, host) = surface(&["query", "write"], |_, _| {
            panic!("introspection made a tool call")
        });
        let answer = run(
            &json!({"tool_calls": true, "script": r#"
            return {
                names: Object.keys(tools),
                has: ['query' in tools, 'nope' in tools],
                types: [typeof tools.query, typeof tools.nope],
                same: tools.query === tools.query,
                name: tools.write.name,
                description: tools.write.description,
                parameters: tools.write.parameters,
                signature: tools.write.signature,
                example: tools.write.example,
                toolKeys: Object.keys(tools.write),
                awaited: (await tools) === tools,
                awaited_tool: (await tools.query) === tools.query,
            };
        "#}),
            host,
        )
        .unwrap();
        assert_eq!(
            answer,
            json!({
                "names": ["query", "write"],
                "has": [true, false],
                "types": ["function", "undefined"],
                "same": true,
                "name": "write",
                "description": "describes write",
                "parameters": {"type": "object"},
                "signature": "write(args?: Record<string, unknown>)",
                "example": "await tools.write({})",
                "toolKeys": ["name", "description", "parameters", "signature", "example"],
                "awaited": true,
                "awaited_tool": true,
            })
        );
        assert!(calls.borrow().is_empty());
    }

    #[test]
    fn proxy_introspection_never_throws_and_exposes_real_keys_and_examples() {
        let defs = vec![
            json!({
                "name": "config",
                "description": "Manage config. List agents via [\"agent\",\"list\"].",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "argv": {"type": "array", "items": {"type": "string", "enum": ["agent", "tools"]}},
                        "options": {"type": "object"}
                    },
                    "required": ["argv"]
                }
            }),
            json!({
                "name": "read_file",
                "description": "Read a file.",
                "parameters": {
                    "type": "object",
                    "properties": {"path": {"type": "string"}},
                    "required": ["path"]
                }
            }),
        ];
        let (_, host) = rich_surface(defs, |_, _| panic!("introspection made a tool call"));
        let answer = run(
            &json!({"tool_calls": true, "script": r#"
            return {
                rootKeys: Object.keys(tools),
                cmdKeys: Object.keys(tools.config),
                subKeys: Object.keys(tools.config.agent),
                flatKeys: Object.keys(tools.read_file),
                flatSpread: {...tools.read_file},
                cmdExample: describeTool('config').example,
                flatExample: describeTool('read_file').example,
            };
        "#}),
            host,
        )
        .unwrap();
        assert_eq!(answer["rootKeys"], json!(["config", "read_file"]));
        assert_eq!(
            answer["cmdKeys"],
            json!([
                "name",
                "description",
                "parameters",
                "signature",
                "example",
                "agent",
                "tools"
            ])
        );
        assert_eq!(
            answer["subKeys"],
            json!(["name", "description", "parameters", "signature", "example"])
        );
        assert_eq!(
            answer["flatKeys"],
            json!(["name", "description", "parameters", "signature", "example"])
        );
        assert_eq!(answer["flatSpread"]["name"], "read_file");
        assert_eq!(
            answer["flatSpread"]["example"],
            "await tools.read_file({ path: \"...\" })"
        );
        assert_eq!(answer["cmdExample"], "await tools.config.agent()");
        assert_eq!(
            answer["flatExample"],
            "await tools.read_file({ path: \"...\" })"
        );
    }

    #[test]
    fn proxy_coercion_and_console_logging_never_fire_phantom_host_calls() {
        let defs = vec![json!({
            "name": "config",
            "description": "Manage config.",
            "parameters": {
                "type": "object",
                "properties": {
                    "argv": {"type": "array", "items": {"type": "string"}},
                    "options": {"type": "object"}
                },
                "required": ["argv"]
            }
        })];
        let (calls, host) = rich_surface(
            defs.clone(),
            |request, _| json!({"result": {"seen": request["arguments"]}}),
        );
        let answer = run(
            &json!({"tool_calls": true, "script": r#"
            console.log(tools.config);
            console.log(tools.config.agent);
            const rootStr = String(tools.config);
            const subStr = String(tools.config.agent);
            const tmpl = `${tools.config}:${tools.config.agent}`;
            const jsonTools = JSON.stringify(tools);
            const jsonConfig = JSON.stringify(tools.config) ?? 'undefined';
            const entries = Object.entries(tools.config).map(([k]) => k);
            const forIn = [];
            for (const k in tools.config) forIn.push(k);
            const spread = {...tools.config};
            const applyResult = await tools.config.apply();
            return {
                rootStr, subStr, tmpl, jsonTools, jsonConfig,
                entries, forIn, spreadName: spread.name, applyResult
            };
        "#}),
            host,
        )
        .unwrap();
        assert_eq!(
            answer["console"],
            json!(["[tool config]", "[tool config.agent]"])
        );
        let result = &answer["result"];
        assert_eq!(result["rootStr"], "[tool config]");
        assert_eq!(result["subStr"], "[tool config.agent]");
        assert_eq!(result["tmpl"], "[tool config]:[tool config.agent]");
        assert_eq!(result["jsonTools"], "{}");
        assert_eq!(result["jsonConfig"], "undefined");
        assert_eq!(
            result["entries"],
            json!(["name", "description", "parameters", "signature", "example"])
        );
        assert_eq!(
            result["forIn"],
            json!(["name", "description", "parameters", "signature", "example"])
        );
        assert_eq!(result["spreadName"], "config");
        assert_eq!(
            *calls.borrow(),
            [json!({"tool_name": "config", "arguments": {"argv": ["apply"]}})],
            "only explicit tools.config.apply() may hit the host; coercion must emit zero calls"
        );
    }

    #[test]
    fn probing_a_missing_tool_does_not_leak_stale_hint_into_later_errors() {
        let (_, host) = surface(&["query"], |_, _| json!({"result": {}}));
        let error = run(
            &json!({"tool_calls": true, "script": "if (tools.nope) {} await tools.query({}); const fn = undefined; return fn();"}),
            host,
        )
        .unwrap_err();
        assert!(error.contains("not a function"), "{error}");
        assert!(
            !error.contains("tools.nope"),
            "stale missing tool leaked: {error}"
        );
    }

    #[test]
    fn wait_throws_clear_error_on_refusal_and_passes_request_id() {
        let defs = vec![json!({
            "name": "agent",
            "description": "Manage agent sessions.",
            "parameters": {
                "type": "object",
                "properties": {
                    "argv": {"type": "array", "items": {"type": "string"}},
                    "options": {"type": "object"}
                },
                "required": ["argv"]
            }
        })];
        let (_, host) = rich_surface(defs.clone(), |_, _| panic!("no host call on refusal"));
        let refused = run(
            &json!({"tool_calls": true, "script": r#"
            try {
                await wait({ok: false, message: "target 'missing' is not allowed", next_call: {tool: "agent", argv: ["list"]}});
            } catch (e) {
                return {name: e.name, message: e.message};
            }
        "#}),
            host,
        )
        .unwrap();
        assert_eq!(refused["name"], "Error");
        assert_eq!(
            refused["message"],
            "target 'missing' is not allowed; next_call: {\"tool\":\"agent\",\"argv\":[\"list\"]}"
        );

        let (calls, host) = rich_surface(defs, |request, _| {
            assert_eq!(request["arguments"]["options"]["request_id"], "r-77");
            json!({"result": {
                "ok": true,
                "session_id": "s-1",
                "view": "last",
                "request": {
                    "request_id": "r-77",
                    "lifecycle_state": "completed",
                    "terminal_reason": null,
                    "terminalized_at": "2026-12-01T00:00:00Z"
                },
                "messages": {"items": [{"role": "assistant", "text": "\"ok\"", "text_truncated": false}]}
            }})
        });
        let done = run(
            &json!({"tool_calls": true, "script": "return await wait({session_id: 's-1', request_id: 'r-77'});"}),
            host,
        )
        .unwrap();
        assert_eq!(done["reply"], "ok");
        assert_eq!(done["request_id"], "r-77");
        assert_eq!(
            *calls.borrow(),
            [
                json!({"tool_name": "agent", "arguments": {"argv": ["read", "s-1"], "options": {"view": "last", "request_id": "r-77"}}})
            ]
        );
    }

    #[test]
    fn chainable_argv_proxy_supports_nested_segments_positional_args_options_and_non_thenable() {
        let defs = vec![
            json!({
                "name": "config",
                "description": "Read and update configuration. Copy agent_did from [\"agent\",\"list\"].",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "argv": {"type": "array", "items": {"type": "string"}},
                        "options": {"type": "object", "additionalProperties": true}
                    },
                    "required": ["argv"]
                }
            }),
            json!({
                "name": "sessions",
                "description": "Inspect session transcripts.",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "argv": {"type": "array", "items": {"type": "string"}},
                        "options": {"type": "object"}
                    },
                    "required": ["argv"]
                }
            }),
            json!({
                "name": "read_file",
                "description": "Read a file.",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "path": {"type": "string"}
                    },
                    "required": ["path"]
                }
            }),
        ];
        let (calls, host) = rich_surface(
            defs,
            |request, _| json!({"result": {"seen": request["arguments"]}}),
        );
        let answer = run(
            &json!({"tool_calls": true, "script": r#"
            const direct = await tools.config({argv: ["agent", "list"]});
            const listed = await tools.config.agent.list();
            const created = await tools.config.agent.create({display_name: "Researcher"});
            const transcript = await tools.sessions.transcript("s-42", {limit: 20});
            const helped = await tools.config.help("agent");
            const hyphen = await tools.config["event-source"].list();
            const numeric = await tools.config.agent.get(7, true);
            const flatMissingSub = typeof tools.read_file.sub;
            const awaitedConfig = (await tools.config) === tools.config;
            const awaitedSub = typeof (await tools.config.agent) === 'function';
            const subThen = tools.config.agent.then === undefined;
            const subName = tools.config.agent.list.name;
            const configSig = tools.config.signature;
            const configEx = tools.config.example;
            const readSig = tools.read_file.signature;
            return {
                direct, listed, created, transcript, helped, hyphen, numeric,
                flatMissingSub, awaitedConfig, awaitedSub, subThen, subName, configSig, configEx, readSig
            };
        "#}),
            host,
        )
        .unwrap();
        assert_eq!(answer["flatMissingSub"], "undefined");
        assert_eq!(answer["awaitedConfig"], true);
        assert_eq!(answer["awaitedSub"], true);
        assert_eq!(answer["subThen"], true);
        assert_eq!(answer["subName"], "config.agent.list");
        assert_eq!(
            answer["configSig"],
            "config(args: { argv: string[]; options?: Record<string, unknown> }) /* also tools.config.<cmd>(...args, options?) */"
        );
        assert_eq!(answer["configEx"], "await tools.config.agent.list()");
        assert_eq!(answer["readSig"], "read_file(args: { path: string })");
        assert_eq!(
            *calls.borrow(),
            [
                json!({"tool_name": "config", "arguments": {"argv": ["agent", "list"]}}),
                json!({"tool_name": "config", "arguments": {"argv": ["agent", "list"]}}),
                json!({"tool_name": "config", "arguments": {"argv": ["agent", "create"], "options": {"display_name": "Researcher"}}}),
                json!({"tool_name": "sessions", "arguments": {"argv": ["transcript", "s-42"], "options": {"limit": 20}}}),
                json!({"tool_name": "config", "arguments": {"argv": ["help", "agent"]}}),
                json!({"tool_name": "config", "arguments": {"argv": ["event-source", "list"]}}),
                json!({"tool_name": "config", "arguments": {"argv": ["agent", "get", "7", "true"]}}),
            ]
        );
    }

    #[test]
    fn chainable_argv_proxy_lifts_top_level_schema_props_and_omits_empty_options() {
        let defs = vec![
            json!({
                "name": "config",
                "description": "Manage config.",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "argv": {"type": "array", "items": {"type": "string"}},
                        "target_id": {"type": "string"},
                        "set": {"type": "object"},
                        "clear": {"type": "array", "items": {"type": "string"}},
                        "options": {"type": "object", "additionalProperties": true}
                    },
                    "required": ["argv"]
                }
            }),
            json!({
                "name": "db",
                "description": "Unified DefraDB tool.",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "argv": {"type": "array", "items": {"type": "string"}},
                        "options": {"type": "object", "additionalProperties": true}
                    },
                    "required": ["argv"]
                }
            }),
        ];
        let (calls, host) = rich_surface(
            defs,
            |request, _| json!({"result": {"seen": request["arguments"]}}),
        );
        run(
            &json!({"tool_calls": true, "script": r#"
            await tools.db.help({});
            await tools.config.schedule.create("s-1", {set: {cron: "*/5 * * * *"}});
            await tools.config.tools.update({target_id: "t1", set: {a: 1}, clear: ["x"]});
            await tools.db.query.find({collection: "Order", fields: ["id"]});
            await tools.config.schedule.update("s-1", {set: {enabled: false}, options: {dry_run: true}, argv: ["ignored"]});
            await tools.db.help({options: {}});
            return "ok";
        "#}),
            host,
        )
        .unwrap();
        assert_eq!(
            *calls.borrow(),
            [
                json!({"tool_name": "db", "arguments": {"argv": ["help"]}}),
                json!({"tool_name": "config", "arguments": {"argv": ["schedule", "create", "s-1"], "set": {"cron": "*/5 * * * *"}}}),
                json!({"tool_name": "config", "arguments": {"argv": ["tools", "update"], "target_id": "t1", "set": {"a": 1}, "clear": ["x"]}}),
                json!({"tool_name": "db", "arguments": {"argv": ["query", "find"], "options": {"collection": "Order", "fields": ["id"]}}}),
                json!({"tool_name": "config", "arguments": {"argv": ["schedule", "update", "s-1"], "set": {"enabled": false}, "options": {"dry_run": true}}}),
                json!({"tool_name": "db", "arguments": {"argv": ["help"]}}),
            ]
        );
    }

    #[test]
    fn command_tools_accept_array_args_and_non_json_returns_coerce_to_null() {
        let defs = vec![
            json!({
                "name": "db",
                "description": "Unified DefraDB tool.",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "argv": {"type": "array", "items": {"type": "string"}},
                        "options": {"type": "object", "additionalProperties": true}
                    },
                    "required": ["argv"]
                }
            }),
            json!({
                "name": "config",
                "description": "Manage config.",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "argv": {"type": "array", "items": {"type": "string"}},
                        "target_id": {"type": "string"},
                        "set": {"type": "object"},
                        "clear": {"type": "array", "items": {"type": "string"}},
                        "options": {"type": "object", "additionalProperties": true}
                    },
                    "required": ["argv"]
                }
            }),
            json!({
                "name": "read_file",
                "description": "Read a file.",
                "parameters": {
                    "type": "object",
                    "properties": {"path": {"type": "string"}},
                    "required": ["path"]
                }
            }),
        ];
        let (calls, host) = rich_surface(
            defs.clone(),
            |request, _| json!({"result": {"seen": request["arguments"]}}),
        );
        let answer = run(
            &json!({"tool_calls": true, "script": r#"
            await tools.db.help(['schema', 'collection']);
            await tools.db.query(['find'], {collection: 'Order', limit: 5});
            await tools.db(['help', 'schema']);
            await tools.db(['query', 'find'], {collection: 'Order', fields: ['id']});
            await tools.config(['schedule', 'create', 's-1'], {set: {cron: '*/5 * * * *'}, dry_run: true});
            await tools.config.agent.get([7, true]);
            await tools.read_file({path: 'a.txt'}, undefined);
            let flatArrErr;
            try { await tools.read_file(['a.txt']); } catch (e) { flatArrErr = e.message; }
            let badElemErr;
            try { await tools.db.help([{bad: 1}]); } catch (e) { badElemErr = e.message; }
            let badRootElem;
            try { await tools.db([{x: 1}]); } catch (e) { badRootElem = e.message; }
            let badRootTrailing;
            try { await tools.db(['help'], 'not-an-object'); } catch (e) { badRootTrailing = e.message; }
            let sparseRootErr;
            try { await tools.db(['help', , 'schema']); } catch (e) { sparseRootErr = e.message; }
            let sparseChainErr;
            try { await tools.db.help(['schema', , 'collection']); } catch (e) { sparseChainErr = e.message; }
            let extraObjArgErr;
            try { await tools.read_file({path: 'a.txt'}, 'extra'); } catch (e) { extraObjArgErr = e.message; }
            return {flatArrErr, badElemErr, badRootElem, badRootTrailing, sparseRootErr, sparseChainErr, extraObjArgErr};
        "#}),
            host,
        )
        .unwrap();
        assert!(
            answer["flatArrErr"]
                .as_str()
                .unwrap()
                .contains("a tool call expects an object of arguments"),
            "{answer}"
        );
        assert!(
            answer["badElemErr"]
                .as_str()
                .unwrap()
                .contains("expects leading primitive arguments"),
            "{answer}"
        );
        for key in ["badRootElem", "badRootTrailing", "sparseRootErr"] {
            assert!(
                answer[key]
                    .as_str()
                    .unwrap()
                    .contains("tools.db array form expects an array of primitive arguments and an optional options object"),
                "{key}: {answer}"
            );
        }
        assert!(
            answer["sparseChainErr"]
                .as_str()
                .unwrap()
                .contains("expects leading primitive arguments"),
            "{answer}"
        );
        assert!(
            answer["extraObjArgErr"]
                .as_str()
                .unwrap()
                .contains("a tool call accepts a single arguments object"),
            "{answer}"
        );
        assert_eq!(
            *calls.borrow(),
            [
                json!({"tool_name": "db", "arguments": {"argv": ["help", "schema", "collection"]}}),
                json!({"tool_name": "db", "arguments": {"argv": ["query", "find"], "options": {"collection": "Order", "limit": 5}}}),
                json!({"tool_name": "db", "arguments": {"argv": ["help", "schema"]}}),
                json!({"tool_name": "db", "arguments": {"argv": ["query", "find"], "options": {"collection": "Order", "fields": ["id"]}}}),
                json!({"tool_name": "config", "arguments": {"argv": ["schedule", "create", "s-1"], "set": {"cron": "*/5 * * * *"}, "options": {"dry_run": true}}}),
                json!({"tool_name": "config", "arguments": {"argv": ["agent", "get", "7", "true"]}}),
                json!({"tool_name": "read_file", "arguments": {"path": "a.txt"}}),
            ]
        );

        for script in [
            "return () => 1;",
            "return Symbol('x');",
            "return {toJSON() { return undefined; }};",
            "return tools.db;",
            "return undefined;",
        ] {
            let (_, host) = rich_surface(defs.clone(), |_, _| json!({"result": null}));
            let out = run(&json!({"tool_calls": true, "script": script}), host).unwrap();
            assert_eq!(out, Value::Null, "{script}");
        }

        let (_, host) = rich_surface(defs, |_, _| json!({"result": null}));
        let with_console = run(
            &json!({"tool_calls": true, "script": "console.log('hi'); return () => 1;"}),
            host,
        )
        .unwrap();
        assert_eq!(with_console, json!({"result": null, "console": ["hi"]}));

        let protocol_err = run(
            &json!({"tool_calls": true, "script": "return await tools.db(['help']);"}),
            |request| {
                let req: Value = serde_json::from_str(&request).unwrap();
                if req.get("describe") == Some(&Value::Null) {
                    Ok(json!({"result": ["db"]}).to_string())
                } else {
                    Ok(json!({"unexpected": true}).to_string())
                }
            },
        )
        .unwrap_err();
        assert!(
            protocol_err.contains("ScriptHostProtocolMismatch"),
            "{protocol_err}"
        );
    }

    #[test]
    fn js_reserved_proxy_props_match_discover_constant() {
        let js_props = run(
            &json!({"script": "return [...__RESERVED_PROPS].sort();"}),
            |_| panic!("unexpected host call"),
        )
        .unwrap();
        let mut rust_props: Vec<&str> = discover::RESERVED_PROXY_PROPS.to_vec();
        rust_props.sort_unstable();
        assert_eq!(js_props, json!(rust_props));
    }

    #[test]
    fn require_is_not_defined_surfaces_sandbox_hint() {
        let error = run(
            &json!({"script": "const fs = require('fs'); return fs;"}),
            |_| panic!("unexpected host call"),
        )
        .unwrap_err();
        assert!(
            error.contains("Hint: Node's require()/fs are unavailable in the script sandbox; use await tools.read({path: ...}), tools.write(...), or tools.list_files({})."),
            "{error}"
        );
    }

    #[test]
    fn kebab_dot_chain_reference_error_surfaces_bracket_and_camel_hint() {
        let defs = vec![json!({
            "name": "config",
            "description": "Manage config.",
            "parameters": {
                "type": "object",
                "properties": {
                    "argv": {"type": "array", "items": {"type": "string"}},
                    "options": {"type": "object"}
                },
                "required": ["argv"]
            }
        })];
        let (_, host) = rich_surface(defs.clone(), |_, _| panic!("unexpected tool call"));
        let err = run(
            &json!({"tool_calls": true, "script": "return await tools.config.event-source.list();"}),
            host,
        )
        .unwrap_err();
        assert!(
            err.contains("Hint: JavaScript parses 'tools.config.event-source' as subtraction (tools.config.event - source). Use bracket syntax tools.config[\"event-source\"] or camelCase tools.config.eventSource instead."),
            "{err}"
        );

        let (_, host) = rich_surface(defs.clone(), |_, _| panic!("unexpected tool call"));
        let err = run(
            &json!({"tool_calls": true, "script": "return await tools.config.agent-target.create({});"}),
            host,
        )
        .unwrap_err();
        assert!(
            err.contains("tools.config[\"agent-target\"]")
                && err.contains("tools.config.agentTarget"),
            "{err}"
        );

        let (_, host) = rich_surface(defs.clone(), |_, _| panic!("unexpected tool call"));
        let err = run(
            &json!({"tool_calls": true, "script": "return await tools.github-search({});"}),
            host,
        )
        .unwrap_err();
        assert!(
            err.contains("Use bracket syntax tools[\"github-search\"] instead.")
                && !err.contains("githubSearch"),
            "{err}"
        );

        // Normal subtraction, non-tools dot-subtraction, and quoted kebab strings must not trigger a false hint.
        for script in [
            "const obj = {count: 3}; return obj.count - missingVar;",
            "const order = {price: 10}; return order.price-discount;",
            "const s = 'tools.config.event-source'; return source;",
        ] {
            let (_, host) = rich_surface(defs.clone(), |_, _| panic!("unexpected tool call"));
            let err = run(&json!({"tool_calls": true, "script": script}), host).unwrap_err();
            assert!(!err.contains("Hint: JavaScript parses"), "{script}: {err}");
        }
    }

    #[test]
    fn chain_normalizes_camel_and_snake_subresources_and_strips_duplicate_prefixes() {
        let defs = vec![
            json!({
                "name": "config",
                "description": "Manage config.",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "argv": {"type": "array", "items": {"type": "string"}},
                        "target_id": {"type": "string"},
                        "set": {"type": "object"},
                        "options": {"type": "object", "additionalProperties": true}
                    },
                    "required": ["argv"]
                }
            }),
            json!({
                "name": "db",
                "description": "Unified DefraDB tool.",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "argv": {"type": "array", "items": {"type": "string"}},
                        "options": {"type": "object", "additionalProperties": true}
                    },
                    "required": ["argv"]
                }
            }),
            json!({
                "name": "custom_cmd",
                "description": "Custom command tool with snake_case declared subcommand.",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "argv": {"type": "array", "items": {"type": "string", "enum": ["my_sub"]}},
                        "options": {"type": "object"}
                    },
                    "required": ["argv"]
                }
            }),
            json!({
                "name": "custom_kebab",
                "description": "Custom command tool with kebab-case declared subcommand.",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "argv": {"type": "array", "items": {"type": "string", "enum": ["event-source"]}},
                        "options": {"type": "object"}
                    },
                    "required": ["argv"]
                }
            }),
            json!({
                "name": "make",
                "description": "Run make targets (no declared enum).",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "argv": {"type": "array", "items": {"type": "string"}}
                    },
                    "required": ["argv"]
                }
            }),
            json!({
                "name": "npm",
                "description": "Run npm commands (no declared enum).",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "argv": {"type": "array", "items": {"type": "string"}}
                    },
                    "required": ["argv"]
                }
            }),
            json!({
                "name": "read_file",
                "description": "Read a file.",
                "parameters": {
                    "type": "object",
                    "properties": {"path": {"type": "string"}},
                    "required": ["path"]
                }
            }),
        ];
        let (calls, host) = rich_surface(
            defs,
            |request, _| json!({"result": {"seen": request["arguments"]}}),
        );
        run(
            &json!({"tool_calls": true, "script": r#"
            await tools.config.eventSource.list();
            await tools.config.event_source.list();
            await tools.config.agentTarget.create("my_target", {display_name: "Helper"});
            await tools.config.agent_target.get("my_target");
            await tools.config.mcpService.list();
            await tools.config.pluginSource.get("my_plugin");
            await tools.config.datastoreSurface.list();
            await tools.db.p2p.enrollment.renewalPolicy({auto_renew: true});
            await tools.db.help.query.field_page();
            await tools.config.help.eventSource();
            await tools.config.help.page.sdk.useQuery();
            await tools.config.page.help.sdk.useQuery();
            await tools.custom_cmd.my_sub("keep_arg");
            await tools.custom_kebab.eventSource();
            await tools.make.build_all();
            await tools.npm.run.buildProd();
            await tools.read_file({path: "a_b.txt"});
            await tools.db.help(["help"]);
            await tools.config.help(["help"]);
            await tools.db.help(["help", "schema"]);
            await tools.db.query({argv: ["query", "find"], options: {collection: "Order"}});
            await tools.db.query({argv: ["find"], collection: "Order"});
            await tools.config.eventSource(["eventSource", "list"]);
            await tools.config.agent.get("agent");
            return "ok";
        "#}),
            host,
        )
        .unwrap();
        assert_eq!(
            *calls.borrow(),
            [
                json!({"tool_name": "config", "arguments": {"argv": ["event-source", "list"]}}),
                json!({"tool_name": "config", "arguments": {"argv": ["event-source", "list"]}}),
                json!({"tool_name": "config", "arguments": {"argv": ["agent-target", "create", "my_target"], "options": {"display_name": "Helper"}}}),
                json!({"tool_name": "config", "arguments": {"argv": ["agent-target", "get", "my_target"]}}),
                json!({"tool_name": "config", "arguments": {"argv": ["mcp-service", "list"]}}),
                json!({"tool_name": "config", "arguments": {"argv": ["plugin-source", "get", "my_plugin"]}}),
                json!({"tool_name": "config", "arguments": {"argv": ["datastore-surface", "list"]}}),
                json!({"tool_name": "db", "arguments": {"argv": ["p2p", "enrollment", "renewal-policy"], "options": {"auto_renew": true}}}),
                json!({"tool_name": "db", "arguments": {"argv": ["help", "query", "field_page"]}}),
                json!({"tool_name": "config", "arguments": {"argv": ["help", "event-source"]}}),
                json!({"tool_name": "config", "arguments": {"argv": ["help", "page", "sdk", "useQuery"]}}),
                json!({"tool_name": "config", "arguments": {"argv": ["page", "help", "sdk", "useQuery"]}}),
                json!({"tool_name": "custom_cmd", "arguments": {"argv": ["my_sub", "keep_arg"]}}),
                json!({"tool_name": "custom_kebab", "arguments": {"argv": ["event-source"]}}),
                json!({"tool_name": "make", "arguments": {"argv": ["build_all"]}}),
                json!({"tool_name": "npm", "arguments": {"argv": ["run", "buildProd"]}}),
                json!({"tool_name": "read_file", "arguments": {"path": "a_b.txt"}}),
                json!({"tool_name": "db", "arguments": {"argv": ["help"]}}),
                json!({"tool_name": "config", "arguments": {"argv": ["help"]}}),
                json!({"tool_name": "db", "arguments": {"argv": ["help", "schema"]}}),
                json!({"tool_name": "db", "arguments": {"argv": ["query", "find"], "options": {"collection": "Order"}}}),
                json!({"tool_name": "db", "arguments": {"argv": ["query", "find"], "options": {"collection": "Order"}}}),
                json!({"tool_name": "config", "arguments": {"argv": ["event-source", "list"]}}),
                json!({"tool_name": "config", "arguments": {"argv": ["agent", "get", "agent"]}}),
            ]
        );
    }

    #[test]
    fn discovery_helpers_are_accessible_on_tools_proxy_without_shadowing_real_tools() {
        let defs = vec![json!({
            "name": "read_file",
            "description": "Read a file.",
            "parameters": {
                "type": "object",
                "properties": {"path": {"type": "string"}},
                "required": ["path"]
            }
        })];
        let (_, host) = rich_surface(defs, |_, _| panic!("no tool calls"));
        let answer = run(
            &json!({"tool_calls": true, "script": r#"
            return {
                sameList: tools.listTools === listTools,
                sameSearch: tools.searchTools === searchTools,
                sameDescribe: tools.describeTool === describeTool,
                listed: tools.listTools(),
                searched: tools.searchTools('file'),
                described: tools.describeTool('read_file').name,
                keys: Object.keys(tools),
            };
        "#}),
            host,
        )
        .unwrap();
        assert_eq!(answer["sameList"], true);
        assert_eq!(answer["sameSearch"], true);
        assert_eq!(answer["sameDescribe"], true);
        assert_eq!(answer["listed"][0]["name"], "read_file");
        assert_eq!(answer["searched"][0]["name"], "read_file");
        assert_eq!(answer["described"], "read_file");
        assert_eq!(answer["keys"], json!(["read_file"]));

        // If a real tool is named searchTools, tools.searchTools invokes the real tool.
        let (calls, host) = surface(&["searchTools"], |_, _| json!({"result": "real-tool"}));
        let shadowed = run(
            &json!({"tool_calls": true, "script": "return {called: await tools.searchTools({q: 'x'}), globalStillWorks: searchTools('search').length};"}),
            host,
        )
        .unwrap();
        assert_eq!(shadowed["called"], "real-tool");
        assert_eq!(shadowed["globalStillWorks"], 1);
        assert_eq!(
            *calls.borrow(),
            [json!({"tool_name": "searchTools", "arguments": {"q": "x"}})]
        );
    }

    #[test]
    fn progressive_discovery_uses_one_host_call_and_zero_js_mode_matches_js_globals() {
        let defs = vec![
            json!({
                "name": "read_file",
                "description": "Read a UTF-8 file under workspace.\nMore details here.",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "path": {"type": "string"},
                        "offset": {"type": "integer"},
                        "limit": {"type": "integer"}
                    },
                    "required": ["path"]
                }
            }),
            json!({
                "name": "config",
                "description": "Read or update agent configuration.",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "argv": {"type": "array", "items": {"type": "string"}},
                        "options": {"type": "object"}
                    },
                    "required": ["argv"]
                }
            }),
        ];
        let host_calls = Rc::new(Cell::new(0usize));
        let count_js = host_calls.clone();
        let defs_js = defs.clone();
        let js_answer = run(
            &json!({"tool_calls": true, "script": r#"
            const all = listTools();
            const filtered = listTools('file');
            const hits = searchTools('offset file');
            const desc = describeTool('config');
            return {
                all, filtered, hits, desc,
                offProxy: ['listTools' in tools, 'searchTools' in tools, 'describeTool' in tools],
            };
        "#}),
            move |request| {
                count_js.set(count_js.get() + 1);
                let request: Value = serde_json::from_str(&request).unwrap();
                assert_eq!(request, json!({"describe_all": true}));
                Ok(json!({"result": defs_js}).to_string())
            },
        )
        .unwrap();
        assert_eq!(
            host_calls.get(),
            1,
            "all discovery cached from one describe_all call"
        );
        assert_eq!(js_answer["offProxy"], json!([false, false, false]));
        assert_eq!(js_answer["desc"]["example"], "await tools.config.help()");

        let (_, zero_host) = rich_surface(defs.clone(), |_, _| panic!("no tool calls"));
        let zero_list = run(&json!({"tool_calls": true, "discover": "list"}), zero_host).unwrap();
        assert_eq!(zero_list, js_answer["all"]);

        let (_, zero_host) = rich_surface(defs.clone(), |_, _| panic!("no tool calls"));
        let zero_filtered = run(
            &json!({"tool_calls": true, "discover": "list file"}),
            zero_host,
        )
        .unwrap();
        assert_eq!(zero_filtered, js_answer["filtered"]);

        let (_, zero_host) = rich_surface(defs.clone(), |_, _| panic!("no tool calls"));
        let zero_search = run(
            &json!({"tool_calls": true, "discover": "search offset file"}),
            zero_host,
        )
        .unwrap();
        assert_eq!(zero_search, js_answer["hits"]);

        let (_, zero_host) = rich_surface(defs, |_, _| panic!("no tool calls"));
        let zero_desc = run(
            &json!({"tool_calls": true, "discover": "describe config"}),
            zero_host,
        )
        .unwrap();
        assert_eq!(zero_desc, js_answer["desc"]);
    }

    #[test]
    fn discovery_falls_back_when_host_lacks_describe_all_or_catalog_exceeds_limit() {
        for err_msg in [
            "expected {tool_name, arguments} or {sleep_ms}, {describe} or {batch}: unknown field",
            "the tool catalog exceeds 1 MiB; describe tools individually",
        ] {
            let answer = run(&json!({"tool_calls": true, "discover": "list"}), move |request| {
                let request: Value = serde_json::from_str(&request).unwrap();
                let reply = if request.get("describe_all").is_some() {
                    json!({"error": err_msg})
                } else if request.get("describe") == Some(&Value::Null) {
                    json!({"result": ["read_file"]})
                } else {
                    json!({"result": {"name": "read_file", "description": "Read a file.", "parameters": {"type": "object", "properties": {"path": {"type": "string"}}, "required": ["path"]}}})
                };
                Ok(reply.to_string())
            })
            .unwrap();
            assert_eq!(
                answer,
                json!([{"name": "read_file", "summary": "Read a file.", "command": false}])
            );
        }
    }

    #[test]
    fn self_healing_errors_give_one_turn_recovery_with_signature_and_example() {
        let defs = vec![
            json!({
                "name": "read_file",
                "description": "Read a file.",
                "parameters": {
                    "type": "object",
                    "properties": {"path": {"type": "string"}},
                    "required": ["path"]
                }
            }),
            json!({
                "name": "write_file",
                "description": "Write a file.",
                "parameters": {
                    "type": "object",
                    "properties": {"path": {"type": "string"}, "content": {"type": "string"}},
                    "required": ["path", "content"]
                }
            }),
        ];

        let (_, host) = rich_surface(defs.clone(), |_, _| panic!("unexpected tool call"));
        let error = run(
            &json!({"tool_calls": true, "script": "return await tools.read_fil({});"}),
            host,
        )
        .unwrap_err();
        assert!(error.contains("not a function"), "{error}");
        assert!(error.contains("closest matches: read_file"), "{error}");
        assert!(
            error.contains("read_file(args: { path: string })"),
            "{error}"
        );
        assert!(
            error.contains("Example: await tools.read_file({ path: \"...\" })"),
            "{error}"
        );

        let (_, host) = rich_surface(defs.clone(), |_, _| panic!("unexpected tool call"));
        let error = run(
            &json!({"tool_calls": true, "script": "return await tools.read_file.open('a.txt');"}),
            host,
        )
        .unwrap_err();
        assert!(
            error.contains("tools.read_file has no method 'open'"),
            "{error}"
        );
        assert!(
            error.contains("read_file(args: { path: string })"),
            "{error}"
        );
        assert!(
            error.contains("Example: await tools.read_file({ path: \"...\" })"),
            "{error}"
        );

        let (_, host) = rich_surface(defs.clone(), |_, _| panic!("unexpected tool call"));
        let error = run(
            &json!({"tool_calls": true, "script": "return describeTool('read_fil');"}),
            host,
        )
        .unwrap_err();
        assert!(error.contains("did you mean: read_file"), "{error}");
        assert!(
            error.contains("read_file(args: { path: string })"),
            "{error}"
        );
        assert!(
            error.contains("Example: await tools.read_file({ path: \"...\" })"),
            "{error}"
        );

        let (_, host) = rich_surface(defs.clone(), |_, _| panic!("unexpected tool call"));
        let error = run(
            &json!({"tool_calls": true, "script": "return await tools.read_file('a.txt');"}),
            host,
        )
        .unwrap_err();
        assert!(
            error.contains("read_file(args: { path: string })"),
            "{error}"
        );
        assert!(
            error.contains("Example: await tools.read_file({ path: \"...\" })"),
            "{error}"
        );

        let (_, host) = rich_surface(defs, |_, _| json!({"error": "missing field `path`"}));
        let message = run(
            &json!({"tool_calls": true, "script": "try { await tools.read_file({}); } catch (e) { return e.message; }"}),
            host,
        )
        .unwrap();
        let message = message.as_str().unwrap();
        assert!(message.starts_with("missing field `path`\n"), "{message}");
        assert!(
            message.contains("read_file(args: { path: string })"),
            "{message}"
        );
        assert!(
            message.contains("Example: await tools.read_file({ path: \"...\" })"),
            "{message}"
        );
        assert!(message.contains("describeTool(\"read_file\")"), "{message}");
    }

    #[test]
    fn calling_a_name_off_the_surface_says_how_to_list_it() {
        let (calls, host) = surface(&["query"], |_, _| panic!("unexpected tool call"));
        let error = run(
            &json!({"tool_calls": true, "script": "return await tools.nope({});"}),
            host,
        )
        .unwrap_err();
        assert!(error.contains("not a function"), "{error}");
        assert!(error.contains("tools.nope"), "{error}");
        assert!(error.contains("listTools()"), "{error}");
        assert!(error.contains("Object.keys(tools)"), "{error}");
        assert!(calls.borrow().is_empty());
        let error = run(&json!({"script": "return undefined();"}), |_| {
            panic!("unexpected host call")
        })
        .unwrap_err();
        assert!(!error.contains("listTools()"), "{error}");
    }

    /// Answers `healthy` host calls, then reports the invocation stopped.
    fn stops_after(
        healthy: usize,
    ) -> (
        Rc<RefCell<Vec<Value>>>,
        impl Fn(String) -> Result<String, HostError>,
    ) {
        let calls = Rc::new(RefCell::new(Vec::new()));
        let seen = calls.clone();
        (calls, move |request| {
            let mut calls = seen.borrow_mut();
            calls.push(serde_json::from_str(&request).unwrap());
            if calls.len() > healthy {
                Err(HostError::Stopped)
            } else {
                Ok(json!({"result": null}).to_string())
            }
        })
    }

    #[test]
    fn a_stopped_invocation_ends_a_script_that_never_calls_the_host() {
        for script in [
            "while (true) {}",
            "while (true) { try { while (true) {} } catch (e) {} finally { continue; } }",
            "while (true) { try { await (async () => { while (true) {} })(); } catch (e) {} }",
        ] {
            let (calls, host) = stops_after(3);
            let error = run(&json!({"script": script}), host).unwrap_err();
            assert_eq!(error, CANCELLED, "{script}");
            let calls = calls.borrow();
            assert_eq!(calls.len(), 4, "{script}");
            assert!(
                calls.iter().all(|call| call == &json!({"sleep_ms": 0})),
                "{script}"
            );
        }
    }

    #[test]
    fn a_stopped_invocation_ends_a_script_that_catches_the_failed_call() {
        for script in [
            "while (true) { try { await sleep(1); } catch (e) {} }",
            "try { await sleep(1); } catch (e) { return e.message; }",
        ] {
            let (calls, host) = stops_after(0);
            let error = run(&json!({"script": script}), host).unwrap_err();
            assert_eq!(error, CANCELLED, "{script}");
            assert_eq!(*calls.borrow(), [json!({"sleep_ms": 1})], "{script}");
        }
    }

    #[test]
    fn probes_are_rare_and_other_refusals_do_not_cancel() {
        let calls = Rc::new(Cell::new(0u32));
        let seen = calls.clone();
        let loops = 4 * PROBE_EVERY * 10_000;
        let answer = run(
            &json!({"script": format!("let n = 0; for (let i = 0; i < {loops}; i++) n++; return n;")}),
            move |_| {
                seen.set(seen.get() + 1);
                Err(HostError::Failed("refused".into()))
            },
        )
        .unwrap();
        assert_eq!(answer, loops);
        // QuickJS counts each backward jump and call, a few per iteration.
        assert!((4..=16).contains(&calls.get()), "{} probes", calls.get());
    }

    #[test]
    #[ignore = "timing: prints the cost of the interrupt checks on a tight loop"]
    fn measure_probe_overhead() {
        let script = "let n = 0; for (let i = 0; i < 100000000; i++) n++; return n;";
        for label in ["free host", "50us host"] {
            let calls = Rc::new(Cell::new(0u32));
            let seen = calls.clone();
            let slow = label != "free host";
            let started = std::time::Instant::now();
            run(&json!({"script": script}), move |_| {
                seen.set(seen.get() + 1);
                if slow {
                    std::thread::sleep(std::time::Duration::from_micros(50));
                }
                Ok(json!({"result": null}).to_string())
            })
            .unwrap();
            eprintln!("{label}: {:?}, {} probes", started.elapsed(), calls.get());
        }
    }
}
