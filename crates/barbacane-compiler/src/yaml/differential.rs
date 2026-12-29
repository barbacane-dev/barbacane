//! Where the YAML module reads a document differently from libyaml.
//!
//! libyaml, through `yaml_serde`, is the reference. A test reads every YAML
//! and JSON file in the repository, and each fixture under
//! `tests/fixtures/yaml-differential/`, with both, and fails on a difference
//! that belongs to no class in `KNOWN`, or on a class that no longer
//! differs. The `yaml_differential` fuzz target uses the same list.

use serde_json::Value;

/// How two reads of a document differ.
#[derive(Debug, Clone, PartialEq)]
pub enum Difference {
    /// Only the module refused the document.
    OnlyOursFailed { error: String },
    /// Only the reference refused the document.
    OnlyReferenceFailed { error: String },
    /// Both read it, and the values first differ at `pointer`.
    Value {
        pointer: String,
        ours: Value,
        reference: Value,
    },
}

/// How `ours` and `reference` differ, or `None` when both refuse the document
/// or both read the same value.
pub fn compare(
    ours: &Result<Value, String>,
    reference: &Result<Value, String>,
) -> Option<Difference> {
    match (ours, reference) {
        (Err(_), Err(_)) => None,
        (Err(error), Ok(_)) => Some(Difference::OnlyOursFailed {
            error: error.clone(),
        }),
        (Ok(_), Err(error)) => Some(Difference::OnlyReferenceFailed {
            error: error.clone(),
        }),
        (Ok(ours), Ok(reference)) => {
            first_difference(ours, reference, String::new()).map(|(pointer, ours, reference)| {
                Difference::Value {
                    pointer,
                    ours,
                    reference,
                }
            })
        }
    }
}

/// The first JSON pointer at which `a` and `b` differ, with both values there.
fn first_difference(a: &Value, b: &Value, pointer: String) -> Option<(String, Value, Value)> {
    match (a, b) {
        (Value::Object(x), Value::Object(y)) => {
            for key in x.keys().chain(y.keys().filter(|k| !x.contains_key(*k))) {
                let at = format!("{pointer}/{}", key.replace('~', "~0").replace('/', "~1"));
                match (x.get(key), y.get(key)) {
                    (Some(x), Some(y)) => {
                        if let Some(found) = first_difference(x, y, at) {
                            return Some(found);
                        }
                    }
                    (x, y) => {
                        return Some((
                            at,
                            x.cloned().unwrap_or(Value::Null),
                            y.cloned().unwrap_or(Value::Null),
                        ))
                    }
                }
            }
            None
        }
        (Value::Array(x), Value::Array(y)) if x.len() == y.len() => x
            .iter()
            .zip(y)
            .enumerate()
            .find_map(|(i, (x, y))| first_difference(x, y, format!("{pointer}/{i}"))),
        _ if a == b => None,
        _ => Some((pointer, a.clone(), b.clone())),
    }
}

/// A class of construct the module reads differently from libyaml, on purpose.
pub struct KnownDivergence {
    /// Short name of the class.
    pub name: &'static str,
    /// Why the module reads it this way.
    pub reason: &'static str,
    /// A document of the class. It must keep differing, so an entry cannot
    /// outlive the difference it excuses.
    pub example: &'static str,
    /// Whether a difference found on `input` belongs to the class.
    pub matches: fn(input: &str, difference: &Difference) -> bool,
}

/// Every class of difference accepted.
pub static KNOWN: &[KnownDivergence] = &[
    KnownDivergence {
        name: "local tags",
        reason: "libyaml refuses a node carrying a local tag such as `!custom`; the module \
                 reads the node and ignores the tag",
        example: "a: !custom value\n",
        matches: |_, d| reference_refused(d, "invalid type: enum"),
    },
    KnownDivergence {
        name: "`!!null` on a quoted scalar",
        reason: "YAML 1.2 makes a node tagged `!!null` null whatever its text; libyaml refuses \
                 `!!null \"\"`",
        example: "a: !!null \"\"\n",
        matches: |_, d| reference_refused(d, "expected null"),
    },
    KnownDivergence {
        name: "surrogate pairs in escapes",
        reason: "a JSON string may escape a character outside the Basic Multilingual Plane as \
                 a surrogate pair (`\\ud83d\\ude00`); libyaml refuses it, the module reads \
                 the character",
        example: "{\"a\": \"\\ud83d\\ude00\"}\n",
        matches: |_, d| reference_refused(d, "invalid Unicode character escape"),
    },
    KnownDivergence {
        name: "multi-line keys in flow mappings",
        reason: "YAML 1.2 lets a key in a flow mapping span lines, and its `:` start the next \
                 line (yaml-test-suite NJ66, 4MUZ); libyaml keeps YAML 1.1's rule that such a \
                 key fits on one line and refuses the document",
        example: "{ multi\n  line: value}\n",
        matches: |_, d| {
            reference_refused(d, "did not find expected ',' or '}'")
                && reference_refused(d, "while parsing a flow mapping")
        },
    },
    KnownDivergence {
        name: "byte order marks inside a document",
        reason: "YAML 1.2 allows a byte order mark before a document and inside quoted \
                 scalars only; libyaml reads one that begins a node as content and drops one \
                 that begins a line of a block scalar or follows a comment, where the module \
                 skips one before the document and otherwise reads it as content or refuses \
                 the document",
        example: "a: \u{feff}x\n",
        matches: |input, d| match d {
            Difference::OnlyOursFailed { error } => {
                error.contains("a BOM must not appear inside a document")
                    || input.chars().skip(1).any(|c| c == '\u{feff}')
            }
            Difference::Value {
                ours, reference, ..
            } => [ours, reference]
                .iter()
                .any(|v| v.as_str().is_some_and(|text| text.contains('\u{feff}'))),
            _ => false,
        },
    },
    KnownDivergence {
        name: "byte order marks starting the stream",
        reason: "YAML 1.2 lets a byte order mark start the stream, also after its leading \
                 line breaks; libyaml counts it as a column of its line, so it takes a `---` or \
                 a `...` after it for content and the \
                 first key for one indented past the keys after it, refusing a block mapping \
                 with more than one key. The shift can change any construct on that line, so \
                 every difference on such a document belongs here",
        example: "\u{feff}a: 1\nb: 2\n",
        matches: |input, _| {
            input
                .trim_start_matches(['\n', '\r'])
                .starts_with('\u{feff}')
        },
    },
    KnownDivergence {
        name: "block scalars ending the input without a line break",
        reason: "the yaml-test-suite reads the end of the input as a line break (JEF9/02, \
                 L24T/01; yaml/yaml-test-suite#118), so a block scalar whose last line ends \
                 the input keeps one, `text\\n`, in a value or a key; libyaml returns `text`",
        example: "a: |\n  text",
        matches: |input, d| {
            !input.ends_with(['\n', '\r'])
                && match d {
                    Difference::Value {
                        ours: Value::String(ours),
                        reference: Value::String(reference),
                        ..
                    } => ours.strip_suffix('\n') == Some(reference.as_str()),
                    Difference::Value { pointer, .. } => {
                        pointer.ends_with('\n') && input.contains(['|', '>'])
                    }
                    _ => false,
                }
        },
    },
    KnownDivergence {
        name: "angle and time tags",
        reason: "the YAML library the module uses reads `!!radians`, `!!degrees` and `!!time` \
                 only with a feature the module leaves off, and refuses a node carrying one; \
                 libyaml keeps the node's scalar as a string, as under any tag it does not \
                 resolve",
        example: "a: !!radians 1\n",
        matches: |_, d| {
            matches!(d, Difference::OnlyOursFailed { error }
                if error.contains("requires the `robotics` Cargo feature"))
        },
    },
    KnownDivergence {
        name: "unknown tags on plain scalars",
        reason: "libyaml keeps a plain scalar under a tag it does not resolve (`!!foo 1`, an \
                 empty `!!foo`) as a string; the module ignores the tag and resolves the \
                 scalar as a number, a boolean or null",
        example: "a: !!foo 1\nb: !!foo\n",
        matches: |input, d| {
            input.contains('!')
                && matches!(d, Difference::Value {
                    ours: ours @ (Value::Null | Value::Number(_) | Value::Bool(_)),
                    reference: Value::String(text),
                    ..
                } if crate::yaml::from_str::<Value>(text).ok().as_ref() == Some(ours))
        },
    },
    KnownDivergence {
        name: "core tags on content of another type",
        reason: "YAML 1.2 makes a node tagged `!!int`, `!!float`, `!!bool`, `!!null` or \
                 `!!binary` whose content is not of that type invalid, as in `!!int 1_000`, \
                 `!!int 0X1F` and `!!null a`; libyaml reads it as a string, the module refuses \
                 the document",
        example: "!!int :\n",
        matches: |_, d| {
            matches!(d, Difference::OnlyOursFailed { error } if [
                "invalid u64",
                "invalid i64",
                "invalid u128",
                "invalid i128",
                "invalid boolean",
                "invalid floating point",
                "unexpected value for unit",
                "Underscores are disabled",
                "Uppercase radix prefixes are disabled",
                "unsupported tag `!!",
                "cannot deserialize tagged scalar into string",
            ]
            .iter()
            .any(|message| error.contains(message)))
        },
    },
    KnownDivergence {
        name: "malformed tags",
        reason: "a tag such as `!!str!` or `!!!str` is not a YAML 1.2 tag; libyaml reads one, \
                 the module refuses the document",
        example: "a: !!str! x\n",
        matches: |_, d| {
            matches!(d, Difference::OnlyOursFailed { error }
                if error.contains("while scanning a tag") || error.contains("while parsing a tag"))
        },
    },
    KnownDivergence {
        name: "comments not preceded by whitespace",
        reason: "YAML 1.2 requires whitespace before a comment, as in `| #`; libyaml reads \
                 `|#`, the module refuses the document",
        example: "a: |#\n  x\n",
        matches: |_, d| {
            matches!(d, Difference::OnlyOursFailed { error }
                if error.contains("comments must be separated from other tokens by whitespace"))
        },
    },
    KnownDivergence {
        name: "next-line and Unicode line separators",
        reason: "YAML 1.2 no longer breaks lines at U+0085, U+2028 or U+2029; libyaml, \
                 following YAML 1.1, does, the module keeps them as characters",
        example: "a: \"x\u{85}y\"\n",
        matches: |input, d| {
            input.contains(['\u{85}', '\u{2028}', '\u{2029}'])
                && matches!(
                    d,
                    Difference::Value { .. } | Difference::OnlyOursFailed { .. }
                )
        },
    },
    KnownDivergence {
        name: "bare carriage returns",
        reason: "the readers disagree on block scalars and keys in a document that breaks \
                 lines with a carriage return alone; a spec uses LF or CRLF",
        example: "?\r?\r>\r",
        matches: |input, _| has_bare_carriage_return(input),
    },
    KnownDivergence {
        name: "anchor names with punctuation",
        reason: "YAML 1.2 lets an anchor name hold any character but whitespace and flow \
                 indicators (`&a:b`); libyaml ends it at the first character other than a \
                 letter, digit, `-` or `_`, and reads the rest as content",
        example: "a: &x:y\n",
        matches: |input, d| {
            has_punctuated_anchor(input)
                && matches!(
                    d,
                    Difference::Value { .. } | Difference::OnlyOursFailed { .. }
                )
        },
    },
    KnownDivergence {
        name: "keys equal as integers",
        reason: "YAML 1.2 makes two keys equal when their tags and canonical forms are, so \
                 `10`, `+10` and `0xA`, all the integer 10, are one key, and the last is kept; \
                 libyaml compares keys by their text and keeps each",
        example: "10: a\n0xA: b\n",
        matches: |input, d| {
            has_keys_equal_as_integers(input)
                && matches!(d, Difference::Value { pointer, ours: Value::Null, .. }
                    if pointer.rsplit('/').next().and_then(integer_value).is_some())
        },
    },
    KnownDivergence {
        name: "block content not indented past its key",
        reason: "YAML 1.2 indents a node that starts on the line after its key (`a:` or `?`) \
                 past the key; libyaml reads an unindented block scalar there, the module \
                 refuses the document",
        example: "a:\n>\n x\n",
        matches: |_, d| {
            matches!(d, Difference::OnlyOursFailed { error }
                if error.contains("simple key expected ':'"))
        },
    },
    KnownDivergence {
        name: "tabs indenting a line of a flow collection",
        reason: "YAML 1.2 indents a line of a flow collection inside a block collection with \
                 spaces, and refuses a tab there (yaml-test-suite Y79Y/003); libyaml reads the \
                 tab as indentation, the module refuses the document",
        example: "- [\n\tfoo,\n foo\n ]\n",
        matches: |input, d| {
            input.contains("\n\t")
                && matches!(d, Difference::OnlyOursFailed { error }
                    if error.contains("tabs disallowed within this context"))
        },
    },
    KnownDivergence {
        name: "`!!null` on mapping keys",
        reason: "a JSON value's keys are strings, and serde-saphyr refuses a null tagged \
                 `!!null` as a string (`!!null : 1`, `!!null ~: 1`); libyaml reads the key as \
                 its text",
        example: "!!null : 1\n",
        matches: |input, d| {
            input.contains("!!null")
                && matches!(d, Difference::OnlyOursFailed { error }
                    if error.contains("cannot deserialize null into string"))
        },
    },
    KnownDivergence {
        name: "`?` without whitespace after it in flow collections",
        reason: "YAML 1.2 takes `?` for an explicit key only when whitespace follows it, so \
                 `{?a: 1}` has the key `?a` and `[?:]` the key `?`, and `[?]]` is invalid; in a \
                 flow collection libyaml takes `?` for an explicit key whatever follows, reading \
                 the key `a`, an empty key, and `[?]]` as `[{\"\": null}]`. The plain scalar \
                 can take in what libyaml reads after the `?`: a quoted scalar or a tag, so that \
                 the quotes no longer pair and the module refuses the document (`{?\"[\"}`), or \
                 a key libyaml reads as empty, whose value then replaces another empty key's \
                 (`{\"\": 1, ?:a}`). A comma inside the quoted scalar ends the plain scalar, so \
                 `{?\"name, .ext\": 1}` has the keys `?\"name` and `.ext\"` where libyaml reads \
                 `name, .ext`. A quote after the `?` that nothing closes leaves libyaml \
                 scanning a quoted scalar to the end of the input, so libyaml refuses a document \
                 the module reads (`{?\"}`). Beside such a key, the rest of the mapping can \
                 differ in ways a space after the `?` does not settle: libyaml's empty keys \
                 replacing one another's values (`{?,?-,!,?:\\n7}`), or a value libyaml reads \
                 that another class keeps the module from reading (`{?\",0\":-}`, or a malformed \
                 tag after the `?` in `[?!a.b!c \"x,y\"]`). With a space \
                 after each such `?`, the module otherwise reads the document as libyaml does, \
                 or as another class describes: spaced, `[?, :0]` has an empty explicit key \
                 before `,`",
        example: "{?a: 1}\n",
        matches: |input, d| {
            input.contains(['{', '['])
                && match d {
                    Difference::Value { pointer, ours, .. } => {
                        pointer
                            .rsplit('/')
                            .next()
                            .is_some_and(starts_with_question_mark)
                            || ours.as_str().is_some_and(starts_with_question_mark)
                            || (has_unspaced_indicator(input, '?')
                                && (explained_by_unspaced_indicators(input, d)
                                    || question_mark_key_beside(input, pointer)))
                    }
                    Difference::OnlyOursFailed { error } => {
                        (error.contains("misplaced bracket")
                            && (input.contains("?]") || input.contains("?}")))
                            || (has_unspaced_indicator(input, '?')
                                && explained_by_unspaced_indicators(input, d))
                    }
                    Difference::OnlyReferenceFailed { error } => {
                        error.contains("while scanning a quoted scalar")
                            && question_mark_before_quote(input)
                    }
                }
        },
    },
    KnownDivergence {
        name: "`:` followed by a character in flow collections",
        reason: "YAML 1.2 starts a plain scalar with `:` when a character it can hold \
                 follows, so `{!t :a}` and `{? :a}` have the key `:a`; after an empty key, \
                 libyaml takes the `:` for the value indicator, reading `{\"\": \"a\"}`. That \
                 value can replace another empty key's (`{\"\": 1, ! :a}`), also when another \
                 class keeps the module from reading it (`{\"\": 1, ! :!!! a}`), and a quote \
                 after the `:` that the plain scalar takes in can leave the quotes unpaired, so \
                 that the module refuses the document. After a quoted key or a flow \
                 collection and a comment line, YAML 1.2 takes such a `:` for the value \
                 indicator, as libyaml does (`{? ''\\n#\\n:b}` is `{\"\": \"b\"}`); the \
                 module's parser takes it for the start of a plain scalar there too, and \
                 refuses the document. With a space after each such `:`, the module reads the \
                 document as libyaml does",
        example: "{!t :a}\n",
        matches: |input, d| {
            input.contains(['{', '['])
                && match d {
                    Difference::Value { pointer, .. } => {
                        pointer.rsplit('/').next().is_some_and(|key| {
                            key.strip_prefix(':')
                                .is_some_and(|rest| rest.starts_with(|c: char| !c.is_whitespace()))
                        }) || (has_unspaced_indicator(input, ':')
                            && explained_by_unspaced_indicators(input, d))
                    }
                    Difference::OnlyOursFailed { .. } => {
                        has_unspaced_indicator(input, ':')
                            && explained_by_unspaced_indicators(input, d)
                    }
                    Difference::OnlyReferenceFailed { .. } => false,
                }
        },
    },
    KnownDivergence {
        name: "plain `-` in flow collections",
        reason: "YAML 1.2 starts a plain scalar with `-` only when a character it can hold \
                 follows, so `[-]` and `{a: -}` are invalid (yaml-test-suite G5U8); libyaml \
                 reads `-` as a string, the module refuses the document",
        example: "a: [-]\n",
        matches: |_, d| {
            matches!(d, Difference::OnlyOursFailed { error }
                if error.contains("plain scalar cannot start with '-' followed by"))
        },
    },
    KnownDivergence {
        name: "floats past the double range",
        reason: "YAML 1.2 resolves a plain scalar such as `1e400` as a float, which overflows \
                 to infinity, null in a JSON value; libyaml keeps it as a string",
        example: "a: 1e400\n",
        matches: |_, d| {
            matches!(d, Difference::Value {
                ours: Value::Null,
                reference: Value::String(text),
                ..
            } if is_float_literal(text) && text.parse::<f64>().is_ok_and(f64::is_infinite))
        },
    },
    KnownDivergence {
        name: "integers past 64 bits as mapping keys",
        reason: "YAML 1.2 resolves a plain scalar such as `18446744073709551616` or \
                 `0x1FFFFFFFFFFFFFFFF` as an integer, which a value of the module holds up to 64 \
                 bits, so the module refuses the document; libyaml refuses such a value too, but \
                 keeps such a key as a string",
        example: "18446744073709551616: a\n",
        matches: |_, d| {
            matches!(d, Difference::OnlyOursFailed { error }
                if error.contains(" as u128, expected any YAML value")
                    || error.contains(" as i128, expected any YAML value"))
        },
    },
    KnownDivergence {
        name: "unindented lines in a top-level block scalar",
        reason: "YAML 1.2 lets a block scalar at the top of a document hold lines at column 0 \
                 (spec example 9.3), so `|` then `#x` is the text `#x`; libyaml requires them \
                 indented and reads `#x` as a comment",
        example: "|\n#x\n",
        matches: |input, d| {
            input.lines().any(|line| line.starts_with('#'))
                && matches!(d, Difference::Value {
                    pointer,
                    ours: Value::String(_),
                    reference: Value::String(_),
                } if pointer.is_empty())
        },
    },
    KnownDivergence {
        name: "reused anchor names",
        reason: "YAML 1.2 resolves an alias to the last node before it with that anchor, as \
                 the module does; yaml_serde numbers anchors by how many names it has seen, so \
                 once a name is reused an alias can resolve to another anchor's node, or miss \
                 a recursive reference the module refuses (yaml/yaml-serde#18)",
        example: "a: &a 1\nb: &b 2\nc: &a 3\nd: &c 4\nx: *a\n",
        matches: |input, d| {
            has_reused_anchor(input)
                && match d {
                    Difference::Value { .. } => true,
                    Difference::OnlyOursFailed { error } => error.contains("recursive references"),
                    Difference::OnlyReferenceFailed { .. } => false,
                }
        },
    },
    KnownDivergence {
        name: "an empty explicit key before `]` or `,`",
        reason: "in a flow sequence, libyaml reads a `?` followed by nothing but whitespace and \
                 a `]` or `,` as a pair with an empty key, and takes that `]` or `,` for part \
                 of the pair: `[? ]]` reads as `[{\"\": null}]`, `[? ]` is refused, \
                 `[? , : a]` reads as `[{\"\": \"a\"}]` and `[? , , a]` as \
                 `[{\"\": null}, \"a\"]`. YAML 1.2 ends the pair before it, so the module reads \
                 `[? ]`, refuses `[? ]]`, reads `[? , : a]` as two pairs, \
                 `[{\"\": null}, {\"\": \"a\"}]`, and refuses the empty entry of `[? , , a]`",
        example: "[? ]]\n",
        matches: |input, d| match d {
            Difference::OnlyOursFailed { error } => {
                ((error.contains("misplaced bracket") || error.contains("mismatched bracket"))
                    && empty_explicit_keys_before(input, ']').next().is_some())
                    || without_commas_after_empty_explicit_keys(input, false)
                        .is_some_and(|folded| crate::yaml::from_str::<Value>(&folded).is_ok())
            }
            Difference::Value {
                pointer, reference, ..
            } => without_commas_after_empty_explicit_keys(input, true).is_some_and(|folded| {
                crate::yaml::from_str::<Value>(&folded)
                    .is_ok_and(|value| value.pointer(pointer) == Some(reference))
            }),
            Difference::OnlyReferenceFailed { .. } => false,
        },
    },
    KnownDivergence {
        name: "aliases past the expansion budget",
        reason: "the module refuses a document whose aliases expand it to a value that costs \
                 more than 16 times its length plus 1 MiB, so a short document cannot stand for \
                 a huge value (`measure`); libyaml expands it",
        example: "a: &a [x,x,x,x,x,x,x,x,x,x]\nb: &b [*a,*a,*a,*a,*a,*a,*a,*a]\n\
                  c: &c [*b,*b,*b,*b,*b,*b,*b,*b]\nd: &d [*c,*c,*c,*c,*c,*c,*c,*c]\n\
                  e: [*d,*d,*d,*d,*d,*d,*d,*d]\n",
        matches: |_, d| {
            matches!(d, Difference::OnlyOursFailed { error }
                if error.contains("its aliases repeat too much"))
        },
    },
];

/// Each `?` starting an entry of a flow sequence with nothing but whitespace
/// between it and `next`, as the byte offsets of the `?` and of `next`.
fn empty_explicit_keys_before(
    input: &str,
    next: char,
) -> impl Iterator<Item = (usize, usize)> + '_ {
    input.match_indices('?').filter_map(move |(at, _)| {
        let rest = input[at + 1..].trim_start();
        (input[..at].trim_end().ends_with(['[', ',']) && rest.starts_with(next))
            .then(|| (at, input.len() - rest.len()))
    })
}

/// `input` without the `,` after each flow sequence entry of a `?` and nothing
/// but whitespace, the `,` libyaml reads as part of that pair; without the
/// whole entry too when `with_entry`, so the module reads the entry after it as
/// libyaml's pair. `None` when it has none.
fn without_commas_after_empty_explicit_keys(input: &str, with_entry: bool) -> Option<String> {
    let entries: Vec<_> = empty_explicit_keys_before(input, ',').collect();
    if entries.is_empty() {
        return None;
    }
    let mut folded = input.to_string();
    for (at, comma) in entries.into_iter().rev() {
        folded.replace_range(if with_entry { at } else { comma }..=comma, "");
    }
    Some(folded)
}

/// Whether `input` gives the same anchor name to more than one node.
fn has_reused_anchor(input: &str) -> bool {
    let mut names = std::collections::HashSet::new();
    input.split('&').skip(1).any(|rest| {
        let end = rest
            .find(|c: char| c.is_whitespace() || matches!(c, ',' | '[' | ']' | '{' | '}'))
            .unwrap_or(rest.len());
        end > 0 && !names.insert(&rest[..end])
    })
}

/// Where a scan of `input` is, for [`unspaced_indicators`].
enum Scan {
    /// Where a node may start: after `,`, `[` or `{`, an indicator, or a tag or
    /// anchor and the whitespace after it.
    NodeStart,
    /// In a tag or an anchor.
    Property,
    /// In a plain scalar, which a line break does not end.
    Plain,
    /// In a scalar quoted with this character.
    Quoted(char),
    /// After a quoted scalar, a collection or an alias; outside flow
    /// collections, a line break ends it.
    AfterNode,
}

/// The byte offset just past each `?` or `:` in `input` that starts a node in a
/// flow collection and is directly followed by a character other than
/// whitespace, with the indicator. A `:` right after such a `?`, or on the line
/// after a comment that ends a plain scalar or follows a quoted scalar or a
/// flow collection, starts a node too. A `---` or `...` line is a document
/// marker, not the start of a plain scalar. Inside a plain
/// or quoted scalar, `?` and `:` are content; outside flow collections, both
/// parsers read them alike, and a plain scalar holds `,`, `[`, `]`, `{` and `}`,
/// and a `:` directly before one of them. There, a `?` or `:` directly followed
/// by a character starts a plain scalar, and a line break ends a collection or
/// a quoted scalar.
fn unspaced_indicators(input: &str) -> Vec<(usize, char)> {
    let chars: Vec<(usize, char)> = input.char_indices().collect();
    let mut found = Vec::new();
    let mut scan = Scan::NodeStart;
    let mut depth = 0usize;
    // A comment came after a quoted scalar or a flow collection in a flow
    // collection, and nothing but whitespace since.
    let mut comment_after_node = false;
    let mut i = 0;
    while let Some(&(at, c)) = chars.get(i) {
        let next = chars.get(i + 1).map(|&(_, n)| n);
        let spaced = next.is_none_or(char::is_whitespace);
        let after_whitespace = i == 0 || chars[i - 1].1.is_whitespace();
        let line_start = i == 0 || matches!(chars[i - 1].1, '\n' | '\r');
        if line_start && depth == 0 && !matches!(scan, Scan::Quoted(_)) {
            let marker: String = chars.iter().skip(i).take(3).map(|&(_, c)| c).collect();
            if (marker == "---" || marker == "...")
                && chars.get(i + 3).is_none_or(|&(_, c)| c.is_whitespace())
            {
                i += 3;
                scan = Scan::NodeStart;
                continue;
            }
        }
        if c == '#' && after_whitespace && !matches!(scan, Scan::Quoted(_)) {
            while chars.get(i).is_some_and(|&(_, c)| c != '\n' && c != '\r') {
                i += 1;
            }
            if matches!(scan, Scan::AfterNode) {
                comment_after_node = depth > 0;
            } else {
                scan = Scan::NodeStart;
            }
            continue;
        }
        let after_comment = comment_after_node;
        if !c.is_whitespace() {
            comment_after_node = false;
        }
        let in_flow = depth > 0;
        match c {
            _ if matches!(scan, Scan::Plain) && !in_flow => {}
            '[' | '{' if !matches!(scan, Scan::Quoted(_) | Scan::Property) => depth += 1,
            ']' | '}' if !matches!(scan, Scan::Quoted(_)) => depth = depth.saturating_sub(1),
            _ => {}
        }
        scan = match scan {
            Scan::Quoted(quote) => {
                if (quote == '"' && c == '\\') || (quote == '\'' && c == '\'' && next == Some('\''))
                {
                    i += 2;
                    continue;
                }
                if c == quote {
                    Scan::AfterNode
                } else {
                    Scan::Quoted(quote)
                }
            }
            Scan::NodeStart => match c {
                '?' | ':' if !spaced && depth > 0 => {
                    found.push((at + 1, c));
                    Scan::NodeStart
                }
                '?' | ':' if !spaced => Scan::Plain,
                '?' | ':' | '-' if spaced => Scan::NodeStart,
                ',' | '[' | '{' => Scan::NodeStart,
                '!' | '&' => Scan::Property,
                '"' | '\'' => Scan::Quoted(c),
                ']' | '}' | '*' => Scan::AfterNode,
                c if c.is_whitespace() => Scan::NodeStart,
                _ => Scan::Plain,
            },
            Scan::Property => match c {
                ',' => Scan::NodeStart,
                ']' | '}' => Scan::AfterNode,
                c if c.is_whitespace() => Scan::NodeStart,
                _ => Scan::Property,
            },
            Scan::Plain => match c {
                ',' | '[' | '{' if in_flow => Scan::NodeStart,
                ']' | '}' if in_flow => Scan::AfterNode,
                ':' if spaced
                    || (in_flow
                        && next.is_some_and(|n| matches!(n, ',' | '[' | ']' | '{' | '}'))) =>
                {
                    Scan::NodeStart
                }
                _ => Scan::Plain,
            },
            Scan::AfterNode => match c {
                ':' if !spaced && after_comment => {
                    found.push((at + 1, c));
                    Scan::NodeStart
                }
                ',' | '[' | '{' | ':' => Scan::NodeStart,
                '\n' | '\r' if !in_flow => Scan::NodeStart,
                _ => Scan::AfterNode,
            },
        };
        i += 1;
    }
    found
}

/// Whether `input` has `indicator` starting a node with no whitespace after it.
fn has_unspaced_indicator(input: &str, indicator: char) -> bool {
    unspaced_indicators(input)
        .iter()
        .any(|&(_, c)| c == indicator)
}

/// `input` with a space after each `?` and `:` that starts a node with no
/// whitespace after it, as libyaml reads them in a flow collection; `None`
/// when it has none.
fn with_spaced_indicators(input: &str) -> Option<String> {
    let positions = unspaced_indicators(input);
    if positions.is_empty() {
        return None;
    }
    let mut spaced = input.to_string();
    for (at, _) in positions.into_iter().rev() {
        spaced.insert(at, ' ');
    }
    Some(spaced)
}

/// Whether `difference` comes from `?` and `:` read as indicators with no
/// whitespace after them:
///
/// - two values: with those indicators spaced, the module reads libyaml's value
///   at the pointer, or a value differing from it as another known class
///   accepts, or no longer has a key there that only its reading had
///   (libyaml's side is then `Null`, as `first_difference` reports a key one
///   reading lacks); or libyaml's value is under an empty key and the module's
///   mapping there has a key `:` or `?:` followed by that value's text, or by
///   text that reads as it, which covers a `:` libyaml reads as part of a
///   multi-line plain scalar;
/// - a refusal: with those indicators spaced, the module reads the document, or
///   refuses it for a reason of another known class.
fn explained_by_unspaced_indicators(input: &str, difference: &Difference) -> bool {
    let Some(spaced) = with_spaced_indicators(input) else {
        return false;
    };
    match difference {
        Difference::Value {
            pointer, reference, ..
        } => {
            let spaced_explains = match crate::yaml::from_str::<Value>(&spaced) {
                Ok(value) => match value.pointer(pointer) {
                    Some(value) => first_difference(value, reference, pointer.clone()).is_none_or(
                        |(pointer, ours, reference)| {
                            classify(
                                &spaced,
                                &Difference::Value {
                                    pointer,
                                    ours,
                                    reference,
                                },
                            )
                            .is_some()
                        },
                    ),
                    None => {
                        reference.is_null()
                            && crate::yaml::from_str::<Value>(input)
                                .is_ok_and(|ours| ours.pointer(pointer).is_some())
                    }
                },
                // Spaced, the document holds what another class keeps the
                // module from reading, such as a malformed tag after the `?`.
                Err(error) => classify(&spaced, &Difference::OnlyOursFailed { error }).is_some(),
            };
            spaced_explains
                || pointer
                    .strip_suffix('/')
                    .is_some_and(|parent| has_indicator_key_reading_as(input, parent, reference))
        }
        Difference::OnlyOursFailed { .. } => match crate::yaml::from_str::<Value>(&spaced) {
            Ok(_) => true,
            Err(error) => classify(&spaced, &Difference::OnlyOursFailed { error }).is_some(),
        },
        Difference::OnlyReferenceFailed { .. } => false,
    }
}

/// Whether, in the module's reading of `input`, the mapping at `parent` has a
/// key `:` or `?:` followed by `value`'s text when it is a string, or by text
/// that reads as `value` or that the module refuses for a reason of another
/// known class: an entry libyaml reads as an empty key with that value. A
/// multi-line plain scalar is compared by its text, as reading the text again
/// folds its line breaks a second time.
fn has_indicator_key_reading_as(input: &str, parent: &str, value: &Value) -> bool {
    let Ok(ours) = crate::yaml::from_str::<Value>(input) else {
        return false;
    };
    ours.pointer(parent)
        .and_then(Value::as_object)
        .is_some_and(|mapping| {
            mapping.keys().any(|key| {
                key.strip_prefix('?')
                    .unwrap_or(key)
                    .strip_prefix(':')
                    .is_some_and(|text| {
                        text.starts_with(|c: char| !c.is_whitespace())
                            && (value.as_str() == Some(text)
                                || match crate::yaml::from_str::<Value>(text) {
                                    Ok(read) => read == *value,
                                    Err(error) => {
                                        classify(text, &Difference::OnlyOursFailed { error })
                                            .is_some()
                                    }
                                })
                    })
            })
        })
}

/// Whether the module's reading of `input` has, in the mapping holding the
/// value at `pointer`, a key starting with `?` not followed by whitespace: a
/// `?` libyaml reads as an explicit key, past which the two readings of that
/// mapping no longer line up.
fn question_mark_key_beside(input: &str, pointer: &str) -> bool {
    let Some((parent, _)) = pointer.rsplit_once('/') else {
        return false;
    };
    crate::yaml::from_str::<Value>(input).is_ok_and(|ours| {
        ours.pointer(parent)
            .and_then(Value::as_object)
            .is_some_and(|mapping| mapping.keys().any(|key| starts_with_question_mark(key)))
    })
}

/// Whether `input` has a `?` starting a node directly followed by a quote,
/// which libyaml reads as an explicit key and the start of a quoted scalar.
fn question_mark_before_quote(input: &str) -> bool {
    unspaced_indicators(input)
        .iter()
        .any(|&(at, c)| c == '?' && input[at..].starts_with(['"', '\'']))
}

/// Whether `text` starts with `?` not followed by whitespace.
fn starts_with_question_mark(text: &str) -> bool {
    text.strip_prefix('?')
        .is_some_and(|rest| !rest.starts_with(char::is_whitespace))
}

/// Whether `text` is written as a decimal float: digits, `.`, `e`, `E`, `+`
/// and `-` only, with at least one digit.
fn is_float_literal(text: &str) -> bool {
    text.chars().any(|c| c.is_ascii_digit())
        && text
            .chars()
            .all(|c| c.is_ascii_digit() || matches!(c, '.' | 'e' | 'E' | '+' | '-'))
}

/// Whether `input` breaks a line with a carriage return not followed by a
/// line feed.
fn has_bare_carriage_return(input: &str) -> bool {
    let bytes = input.as_bytes();
    bytes
        .iter()
        .enumerate()
        .any(|(i, &b)| b == b'\r' && bytes.get(i + 1) != Some(&b'\n'))
}

/// Whether `input` has an anchor whose name holds a character libyaml does
/// not take in one: anything but a letter, digit, `-` or `_`.
fn has_punctuated_anchor(input: &str) -> bool {
    input.split('&').skip(1).any(|rest| {
        rest.chars()
            .take_while(|c| !c.is_whitespace() && !matches!(c, ',' | '[' | ']' | '{' | '}'))
            .any(|c| !(c.is_ascii_alphanumeric() || c == '-' || c == '_'))
    })
}

/// The text of each mapping key `input` may write: what precedes the first `:`
/// of a line or of a flow mapping entry, without the indentation, `- `
/// sequence indicators, or a tag or anchor before the key.
fn written_keys(input: &str) -> impl Iterator<Item = &str> {
    input
        .lines()
        .flat_map(|line| line.split([',', '{']))
        .map(|entry| {
            let mut key = entry.split([':', '}']).next().unwrap_or("").trim();
            loop {
                key = if let Some(rest) = key
                    .strip_prefix('-')
                    .filter(|rest| rest.starts_with(char::is_whitespace))
                {
                    rest.trim_start()
                } else if key.starts_with(['!', '&']) {
                    key.split_once(char::is_whitespace)
                        .map_or("", |(_, rest)| rest.trim_start())
                } else {
                    return key;
                };
            }
        })
}

/// Whether `input` has two mapping keys spelled differently that are the
/// same integer, such as `10` and `0xA`, or `+1` and `1`.
fn has_keys_equal_as_integers(input: &str) -> bool {
    let mut seen = std::collections::HashMap::new();
    written_keys(input).any(|key| {
        integer_value(key)
            .is_some_and(|value| seen.insert(value, key).is_some_and(|other| other != key))
    })
}

/// The integer `text` writes: decimal with an optional sign, or `0x`, `0o` or
/// `0b` (in either case) followed by digits.
fn integer_value(text: &str) -> Option<i128> {
    let (negative, unsigned) = match text.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, text.strip_prefix('+').unwrap_or(text)),
    };
    let (radix, digits) = [
        ("0x", 16),
        ("0o", 8),
        ("0b", 2),
        ("0X", 16),
        ("0O", 8),
        ("0B", 2),
    ]
    .iter()
    .find_map(|(prefix, radix)| unsigned.strip_prefix(prefix).map(|d| (*radix, d)))
    .unwrap_or((10, unsigned));
    if digits.is_empty() || !digits.chars().all(|c| c.is_digit(radix)) {
        return None;
    }
    let magnitude = i128::from_str_radix(digits, radix).ok()?;
    Some(if negative { -magnitude } else { magnitude })
}

/// Whether `difference` is the reference refusing a document the module
/// reads, with an error containing `message`.
fn reference_refused(difference: &Difference, message: &str) -> bool {
    matches!(difference, Difference::OnlyReferenceFailed { error } if error.contains(message))
}

/// The class `difference` belongs to, if any.
pub fn classify(input: &str, difference: &Difference) -> Option<&'static KnownDivergence> {
    KNOWN
        .iter()
        .find(|class| (class.matches)(input, difference))
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};

    use super::*;

    fn ours(input: &str) -> Result<Value, String> {
        crate::yaml::from_str(input)
    }

    fn reference(input: &str) -> Result<Value, String> {
        yaml_serde::from_str(input).map_err(|e| e.to_string())
    }

    /// Why `input` fails the gate, if it does.
    fn check(input: &str) -> Option<String> {
        let ours = ours(input);
        if let Some(difference) = compare(&ours, &reference(input)) {
            if classify(input, &difference).is_none() {
                return Some(format!("{difference:?}"));
            }
        }
        // What the module writes, libyaml reads back as the same value.
        if let Ok(value) = ours {
            let written = match crate::yaml::to_string(&value) {
                Ok(written) => written,
                Err(e) => return Some(format!("cannot write it back: {e}")),
            };
            match reference(&written) {
                Ok(read_back) if read_back == value => {}
                Ok(read_back) => {
                    return Some(format!(
                        "written back, libyaml reads it differently: {:?}",
                        first_difference(&value, &read_back, String::new())
                    ))
                }
                Err(e) => return Some(format!("written back, libyaml refuses it: {e}")),
            }
        }
        None
    }

    fn root() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
    }

    /// Every YAML and JSON file in the repository, build output and
    /// dependencies left out.
    fn repository_files(dir: &Path, found: &mut Vec<PathBuf>) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let name = entry.file_name().to_string_lossy().to_string();
            if path.is_dir() {
                if !matches!(name.as_str(), "target" | "node_modules" | ".git") {
                    repository_files(&path, found);
                }
            } else if matches!(
                path.extension().and_then(|e| e.to_str()),
                Some("yaml" | "yml" | "json")
            ) {
                found.push(path);
            }
        }
    }

    fn gate(files: &[PathBuf]) {
        let failures: Vec<String> = files
            .iter()
            .filter_map(|path| {
                let input = std::fs::read_to_string(path).ok()?;
                check(&input).map(|why| format!("{}: {why}", path.display()))
            })
            .collect();
        assert!(
            failures.is_empty(),
            "{} files read differently from libyaml:\n{}",
            failures.len(),
            failures.join("\n")
        );
    }

    #[test]
    fn every_repository_file_reads_as_libyaml_reads_it() {
        let mut files = Vec::new();
        repository_files(&root(), &mut files);
        assert!(files.len() > 100, "found only {} files", files.len());
        gate(&files);
    }

    #[test]
    fn every_fixture_reads_as_libyaml_reads_it_or_as_a_known_class() {
        let mut files = Vec::new();
        repository_files(
            &Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/yaml-differential"),
            &mut files,
        );
        assert!(!files.is_empty());
        gate(&files);
    }

    #[test]
    fn classifying_never_panics() {
        let differences = [
            Difference::OnlyOursFailed { error: "x".into() },
            Difference::OnlyReferenceFailed { error: "x".into() },
            Difference::Value {
                pointer: "/0".into(),
                ours: Value::Null,
                reference: Value::String("x".into()),
            },
        ];
        for input in [
            "\u{feff}---",
            "\u{feff}0x1: a",
            "é: 1",
            "0é: 1",
            "&é: 1",
            "&é &é",
            "\r",
            "",
            "{?é",
            "{?\"\\",
            "{?'",
        ] {
            for difference in &differences {
                let _ = classify(input, difference);
            }
        }
    }

    #[test]
    fn unspaced_indicators_are_those_starting_a_node() {
        let found = |input: &str| -> Vec<char> {
            unspaced_indicators(input)
                .into_iter()
                .map(|(_, c)| c)
                .collect()
        };
        assert_eq!(found("{?a: 1}"), ['?']);
        assert_eq!(found("{!t :a}"), [':']);
        assert_eq!(found("{\"\": 1, ?:a}"), ['?', ':']);
        assert_eq!(found("[?! \"a,b\"]"), ['?']);
        assert_eq!(found("{?\n:\"a\"}"), [':']);
        // After a comment, and after a comment that ends a plain scalar.
        assert_eq!(found("{ #\n?\",<\"}"), ['?']);
        assert_eq!(found("{?m #\n:e}"), ['?', ':']);
        assert_eq!(found("{l,?e\n#\n:b}"), ['?', ':']);
        // After a comment that follows a quoted key, and after a document marker.
        assert_eq!(found("{? ''\n#\n:b}"), [':']);
        assert_eq!(found("{l,?\t!custom '\t5x'\n###\n:b}"), [':']);
        assert_eq!(found("---\n{?\"}\"}"), ['?']);
        assert_eq!(found("...\n{?a: 1}"), ['?']);
        // A block-level plain scalar holds flow indicators and quotes, and a
        // `:` before a flow indicator.
        assert_eq!(found("L[': {\"\",! :0}"), [':']);
        assert_eq!(found("L:}[': {\"\",! :0}"), [':']);
        assert_eq!(found("L :[[': {\"\",! :0}"), [':']);
        // A line break at block level ends a collection or a quoted scalar.
        assert_eq!(found("S: {}\nS[': {\"\",! :0}"), [':']);
        assert_eq!(found("n: \"\"\np[': {\"\",! :0}"), [':']);
        assert_eq!(found("1:\n  n: \"\"\n  d[': {\"\",! :0}"), [':']);
        // At block level, `?` or `:` directly followed by a character starts
        // a plain scalar.
        assert_eq!(found("g: ?[\nS[': {\"\",! :0}"), [':']);
        assert_eq!(found("k:\n  ! ??[[x\nS[': {\"\",! :0}"), [':']);
        assert_eq!(found("g: :[x\nS[': {\"\",! :0}"), [':']);
        // Inside scalars, after a JSON-like key, and with whitespace after.
        for input in [
            "{\"a\":\"b\"}",
            "a: http://x",
            "{a: \"x ?y\"}",
            "{a: 'x :y'}",
            "{a: \"x\\\" :y\"}",
            "{l ::}",
            "{a: b\n:c}",
            "{? a: 1, ! : b}",
            "a: b?c",
            "a: x #{?y\n",
            "{a: \"#\" ?x}",
            "a{b: c ?:d\n",
            "{? ''\n#\n: b}",
            "{'a' #c\n: b}",
            "---a\n{?x}",
        ] {
            assert!(found(input).is_empty(), "{input:?}: {:?}", found(input));
        }
    }

    #[test]
    fn every_known_class_still_differs() {
        for class in KNOWN {
            let difference = compare(&ours(class.example), &reference(class.example));
            let Some(difference) = difference else {
                panic!("{}: its example no longer differs", class.name);
            };
            assert!(
                std::ptr::eq(classify(class.example, &difference).unwrap(), class),
                "{}: its example is classified elsewhere",
                class.name
            );
        }
    }
}
