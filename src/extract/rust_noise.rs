//! Names of the Rust standard library: never a use of ours, unless the file says otherwise.

/// Types, traits and variants every file sees without importing them.
const PRELUDE: &[&str] = &[
    "Option", "Some", "None", "Ok", "Err", "Vec", "String", "Box", "Copy", "Send", "Sized", "Sync", "Unpin", "Drop",
    "Fn", "FnMut", "FnOnce", "AsyncFn", "AsyncFnMut", "AsyncFnOnce", "Clone", "PartialEq", "PartialOrd", "Eq", "Ord",
    "AsRef", "AsMut", "Into", "From", "Default", "Iterator", "Extend", "IntoIterator", "DoubleEndedIterator",
    "ExactSizeIterator", "ToOwned", "ToString", "TryFrom", "TryInto", "FromIterator", "Future", "IntoFuture", "drop",
];

pub fn is_prelude(name: &str) -> bool {
    PRELUDE.contains(&name)
}

pub fn is_primitive(name: &str) -> bool {
    matches!(
        name,
        "u8" | "i8" | "u16" | "i16" | "u32" | "i32" | "u64" | "i64" | "u128" | "i128" | "isize" | "usize" | "f32"
            | "f64" | "bool" | "str" | "char"
    )
}

/// A value of `Box<T>` has the methods of `T`.
pub const DEREFS: &[&str] =
    &["Box", "Rc", "Arc", "Ref", "RefMut", "MutexGuard", "RwLockReadGuard", "RwLockWriteGuard", "Pin", "Cow"];

/// Methods that give back a value of the same type.
pub const SAME: &[&str] = &["clone", "to_owned", "as_ref", "as_mut", "borrow", "borrow_mut", "unwrap", "expect"];

pub const STD_MACROS: &[&str] = &[
    "println", "print", "eprintln", "eprint", "format", "format_args", "write", "writeln", "vec", "panic", "assert",
    "assert_eq", "assert_ne", "debug_assert", "debug_assert_eq", "debug_assert_ne", "matches", "todo", "unimplemented",
    "unreachable", "dbg", "env", "option_env", "concat", "stringify", "include_str", "include_bytes", "include", "cfg",
    "line", "file", "column", "module_path", "compile_error", "thread_local", "is_x86_feature_detected",
];

/// Methods of the standard library, sorted. On a value of unknown type they are taken for its own.
const STD_METHODS: &[&str] = &[
    "abs", "accept", "add", "add_assign", "all", "and", "and_then", "any", "append", "arg", "args", "as_bytes",
    "as_deref", "as_deref_mut", "as_micros", "as_millis", "as_mut", "as_mut_ptr", "as_mut_slice", "as_mut_str",
    "as_mut_vec", "as_nanos", "as_os_str", "as_path", "as_ptr", "as_ref", "as_secs", "as_secs_f32", "as_secs_f64",
    "as_slice", "as_str", "back", "back_mut", "binary_search", "binary_search_by", "binary_search_by_key", "borrow",
    "borrow_mut", "by_ref", "bytes", "canonicalize", "capacity", "ceil", "chain", "char_indices", "chars",
    "checked_add", "checked_div", "checked_mul", "checked_sub", "chunk_by", "chunks", "chunks_exact", "clamp", "clear",
    "clone", "clone_from", "clone_from_slice", "cloned", "cmp", "collect", "compare_exchange", "components", "concat",
    "contains", "contains_key", "copied", "copy_from_slice", "cos", "count", "count_ones", "create", "create_dir_all",
    "create_new", "current_dir", "cycle", "dedup", "dedup_by", "dedup_by_key", "deref", "deref_mut", "difference",
    "display", "div", "div_ceil", "div_euclid", "downcast", "downcast_mut", "downcast_ref", "downgrade", "drain",
    "duration_since", "elapsed", "ends_with", "entry", "enumerate", "env", "eq", "eq_ignore_ascii_case", "err",
    "exists", "exp", "expect", "expect_err", "extend", "extend_from_slice", "extension", "fetch_add", "fetch_max",
    "fetch_or", "fetch_sub", "file_name", "file_stem", "file_type", "fill", "filter", "filter_map", "finalize", "find",
    "find_map", "finish", "first", "first_mut", "flat_map", "flatten", "floor", "flush", "fmt", "fold", "for_each",
    "front", "front_mut", "fuse", "ge", "get", "get_mut", "get_or_init", "get_or_insert", "get_or_insert_with",
    "get_unchecked", "gt", "hash", "id", "index", "index_mut", "insert", "insert_str", "inspect", "inspect_err",
    "intersection", "into", "into_boxed_slice", "into_boxed_str", "into_bytes", "into_inner", "into_iter", "into_keys",
    "into_owned", "into_string", "into_values", "is_absolute", "is_alphabetic", "is_alphanumeric", "is_ascii",
    "is_ascii_alphabetic", "is_ascii_alphanumeric", "is_ascii_digit", "is_ascii_hexdigit", "is_ascii_lowercase",
    "is_ascii_punctuation", "is_ascii_uppercase", "is_ascii_whitespace", "is_char_boundary", "is_digit", "is_dir",
    "is_disjoint", "is_empty", "is_err", "is_err_and", "is_file", "is_finite", "is_lowercase", "is_multiple_of",
    "is_nan", "is_negative", "is_none", "is_none_or", "is_numeric", "is_ok", "is_ok_and", "is_positive", "is_relative",
    "is_some", "is_some_and", "is_sorted", "is_subset", "is_superset", "is_symlink", "is_uppercase", "is_whitespace",
    "iter", "iter_mut", "join", "keys", "kill", "kind", "last", "last_mut", "le", "leading_zeros", "leak", "len",
    "len_utf8", "lines", "ln", "load", "lock", "log10", "log2", "lt", "make_ascii_lowercase", "make_ascii_uppercase",
    "map", "map_err", "map_or", "map_or_else", "map_while", "match_indices", "matches", "max", "max_by", "max_by_key",
    "metadata", "min", "min_by", "min_by_key", "modified", "mul", "mul_add", "ne", "neg", "next", "next_back",
    "next_if", "next_if_eq", "not", "now", "nth", "ok", "ok_or", "ok_or_else", "open", "or", "or_default", "or_else",
    "or_insert", "or_insert_with", "output", "parent", "parse", "partial_cmp", "partition", "partition_point", "path",
    "peek", "peekable", "permissions", "poll", "pop", "pop_back", "pop_front", "position", "pow", "powf", "powi",
    "product", "push", "push_back", "push_front", "push_str", "range", "read", "read_dir", "read_exact", "read_line",
    "read_link", "read_to_end", "read_to_string", "recv", "recv_timeout", "reduce", "rem", "rem_euclid", "remove",
    "repeat", "replace", "replace_range", "replacen", "reserve", "resize", "resize_with", "retain", "retain_mut", "rev",
    "reverse", "rfind", "rotate_left", "rotate_right", "round", "rposition", "rsplit", "rsplit_once", "rsplitn",
    "saturating_add", "saturating_mul", "saturating_sub", "scan", "seek", "send", "set", "set_len", "shrink_to_fit",
    "sin", "skip", "skip_while", "sort", "sort_by", "sort_by_cached_key", "sort_by_key", "sort_unstable",
    "sort_unstable_by", "sort_unstable_by_key", "source", "spawn", "splice", "split", "split_ascii_whitespace",
    "split_at", "split_at_mut", "split_first", "split_inclusive", "split_last", "split_off", "split_once",
    "split_terminator", "split_whitespace", "splitn", "sqrt", "stack_size", "starts_with", "status", "stderr", "stdin",
    "stdout", "step_by", "store", "strip_prefix", "strip_suffix", "sub", "sub_assign", "subsec_nanos", "success", "sum",
    "swap", "swap_remove", "symmetric_difference", "sync_all", "take", "take_while", "tan", "then", "then_some",
    "then_with", "to_ascii_lowercase", "to_ascii_uppercase", "to_be_bytes", "to_bits", "to_digit", "to_le_bytes",
    "to_lowercase", "to_ne_bytes", "to_owned", "to_path_buf", "to_str", "to_string", "to_string_lossy", "to_uppercase",
    "to_vec", "total_cmp", "trailing_zeros", "transpose", "trim", "trim_end", "trim_end_matches", "trim_matches",
    "trim_start", "trim_start_matches", "trunc", "truncate", "try_borrow", "try_borrow_mut", "try_fold", "try_for_each",
    "try_from", "try_into", "try_lock", "try_recv", "try_wait", "type_id", "union", "unwrap", "unwrap_err", "unwrap_or",
    "unwrap_or_default", "unwrap_or_else", "unzip", "update", "upgrade", "values", "values_mut", "wait",
    "wait_with_output", "windows", "with", "with_capacity", "with_extension", "with_file_name", "wrapping_add",
    "wrapping_mul", "wrapping_sub", "write", "write_all", "write_fmt", "write_str", "yield_now", "zip",
];

pub fn is_std_method(name: &str) -> bool {
    STD_METHODS.binary_search(&name).is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn std_methods_are_sorted() {
        let out: Vec<_> = STD_METHODS.windows(2).filter(|w| w[0] >= w[1]).collect();
        assert!(out.is_empty(), "{out:?}");
        assert!(is_std_method("abs") && is_std_method("zip") && is_std_method("len") && !is_std_method("load_pieces"));
    }
}
