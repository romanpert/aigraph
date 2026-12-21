//! Names that are never project symbols: language builtins, DOM, test globals.

pub const NOISE_CALLS: &[&str] = &[
    "require", "parseInt", "parseFloat", "isNaN", "isFinite", "setTimeout", "clearTimeout",
    "setInterval", "clearInterval", "requestAnimationFrame", "cancelAnimationFrame",
    "queueMicrotask", "structuredClone", "encodeURIComponent", "decodeURIComponent", "encodeURI",
    "decodeURI", "String", "Number", "Boolean", "Array", "Object", "Symbol", "BigInt", "Date",
    "Error", "TypeError", "RangeError", "Promise", "Map", "Set", "WeakMap", "WeakSet", "RegExp",
    "URL", "URLSearchParams", "Response", "Request", "Headers", "FormData", "Blob", "TextEncoder",
    "TextDecoder", "AbortController", "Uint8Array", "ArrayBuffer", "Float32Array", "alert",
    "confirm", "atob", "btoa", "describe", "it", "test", "expect", "beforeEach", "afterEach",
    "beforeAll", "afterAll", "Image", "Event", "CustomEvent", "WebSocket", "EventSource",
    "IntersectionObserver", "ResizeObserver", "MutationObserver", "Worker", "File", "Proxy",
];

pub const NOISE_RECEIVERS: &[&str] = &[
    "console", "Object", "Array", "JSON", "Math", "Promise", "Number", "String", "Reflect",
    "Symbol", "Date", "Intl", "window", "document", "globalThis", "navigator", "localStorage",
    "sessionStorage", "process", "vi", "jest", "expect", "crypto", "performance", "URL", "Buffer",
    "history", "location", "screen",
];

pub const NOISE_METHODS: &[&str] = &[
    "map", "filter", "forEach", "reduce", "find", "findIndex", "findLast", "some", "every",
    "includes", "push", "pop", "shift", "unshift", "slice", "splice", "concat", "join", "split",
    "trim", "trimStart", "trimEnd", "toString", "then", "catch", "finally", "replace", "replaceAll",
    "startsWith", "endsWith", "toLowerCase", "toUpperCase", "indexOf", "lastIndexOf", "keys",
    "values", "entries", "has", "get", "set", "add", "delete", "clear", "at", "flat", "flatMap",
    "sort", "reverse", "fill", "padStart", "padEnd", "toFixed", "match", "matchAll", "test", "json",
    "text", "blob", "preventDefault", "stopPropagation", "charAt", "substring", "localeCompare",
    "getTime", "toISOString", "toLocaleString", "toLocaleDateString", "toLocaleTimeString", "bind",
    "call", "apply", "addEventListener", "removeEventListener", "focus", "blur", "abort",
    "querySelector", "querySelectorAll", "getAttribute", "setAttribute", "toBe", "toEqual",
    "toHaveBeenCalled", "toHaveBeenCalledWith", "toContain", "toMatch", "toThrow",
];

pub const NOISE_VALUES: &[&str] = &[
    "undefined", "NaN", "Infinity", "window", "document", "console", "globalThis", "process",
    "arguments", "JSON", "Math", "Object", "Array", "String", "Number", "Boolean", "Date",
    "Promise", "Error", "Symbol", "Map", "Set", "require", "module", "exports",
];

pub const NOISE_TYPES: &[&str] = &[
    "Promise", "Record", "Partial", "Required", "Readonly", "Pick", "Omit", "Exclude", "Extract",
    "NonNullable", "ReturnType", "Parameters", "Awaited", "Array", "ReadonlyArray", "Map", "Set",
    "WeakMap", "WeakSet", "Date", "Error", "RegExp", "Function", "Object", "String", "Number",
    "Boolean", "Symbol", "Element", "Event", "MouseEvent", "KeyboardEvent", "PointerEvent",
    "FocusEvent", "DragEvent", "TouchEvent", "WheelEvent", "Response", "Request", "Headers", "URL",
    "URLSearchParams", "FormData", "Blob", "File", "AbortSignal", "AbortController", "Uint8Array",
    "ArrayBuffer", "Iterable", "AsyncIterable", "Iterator", "AsyncIterator", "Generator",
    "AsyncGenerator", "PromiseLike", "InstanceType", "ConstructorParameters", "ThisType",
    "Uppercase", "Lowercase", "Capitalize", "Uncapitalize", "ReactNode", "ReactElement",
    "Node", "Window", "Document", "Storage", "Float32Array", "ReadableStream", "WritableStream",
    "Buffer", "NodeJS", "JSX", "React",
];

/// Calls whose result is a component when bound to a capitalized name.
pub const COMPONENT_WRAPPERS: &[&str] = &["memo", "forwardRef", "dynamic", "lazy", "observer"];

pub const IGNORED_RENDERS: &[&str] = &["Fragment", "Suspense", "StrictMode", "Profiler"];
