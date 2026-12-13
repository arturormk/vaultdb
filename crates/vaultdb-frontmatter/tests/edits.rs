use vaultdb_frontmatter::{Error, Op, Value, edit};

fn set(k: &str, v: Value) -> Op {
    Op::Set {
        key: k.into(),
        value: v,
    }
}
fn s(x: &str) -> Value {
    Value::str(x)
}
fn check(doc: &str, op: Op, expected: &str) {
    let out = edit(doc, &op).unwrap_or_else(|e| panic!("{op:?} failed: {e}"));
    assert_eq!(out, expected, "\n--- op: {op:?}\n--- got:\n{out}");
}

const DOC: &str = "---
# leading comment
title: Old title   # keep me
quantity: 2
location: \"[[Drawer B03]]\"
note: 'single'
tags:
  - a
  - \"b\"   # item comment
topics:
- x
- y
empty:
flow: [1, two]
block: |
  line one
  line two

after: z
---
# Body

Text with --- inside.
";

#[test]
fn replace_scalar_keeps_comment_and_spacing() {
    check(
        DOC,
        set("title", s("New")),
        &DOC.replace("title: Old title   # keep me", "title: New   # keep me"),
    );
}

#[test]
fn replace_keeps_quote_style() {
    check(
        DOC,
        set("note", s("it's")),
        &DOC.replace("note: 'single'", "note: 'it''s'"),
    );
    check(
        DOC,
        set("location", s("[[Shelf]]")),
        &DOC.replace("\"[[Drawer B03]]\"", "\"[[Shelf]]\""),
    );
}

#[test]
fn unsafe_strings_get_quoted() {
    check(
        DOC,
        set("quantity", s("3")),
        &DOC.replace("quantity: 2", "quantity: \"3\""),
    );
    check(
        DOC,
        set("quantity", Value::Int(3)),
        &DOC.replace("quantity: 2", "quantity: 3"),
    );
    check(
        DOC,
        set("quantity", s("yes")),
        &DOC.replace("quantity: 2", "quantity: \"yes\""),
    );
    check(
        DOC,
        set("quantity", s("a: b")),
        &DOC.replace("quantity: 2", "quantity: \"a: b\""),
    );
    check(
        DOC,
        set("quantity", s("two\nlines")),
        &DOC.replace("quantity: 2", "quantity: \"two\\nlines\""),
    );
}

#[test]
fn set_null_and_from_null() {
    check(
        DOC,
        set("quantity", Value::Null),
        &DOC.replace("quantity: 2", "quantity:"),
    );
    check(
        DOC,
        set("empty", s("v")),
        &DOC.replace("empty:\n", "empty: v\n"),
    );
}

#[test]
fn add_new_key_at_end() {
    check(
        DOC,
        set("new", s("v")),
        &DOC.replace("after: z\n", "after: z\nnew: v\n"),
    );
}

#[test]
fn list_value_follows_document_indent() {
    check(
        DOC,
        set("new", Value::List(vec![s("p"), s("[[q]]")])),
        &DOC.replace("after: z\n", "after: z\nnew:\n  - p\n  - \"[[q]]\"\n"),
    );
}

#[test]
fn replace_block_list_with_scalar() {
    check(
        DOC,
        set("tags", s("solo")),
        &DOC.replace(
            "tags:\n  - a\n  - \"b\"   # item comment",
            "tags: solo   # item comment",
        ),
    );
}

#[test]
fn replace_block_scalar() {
    check(
        DOC,
        set("block", s("short")),
        &DOC.replace("block: |\n  line one\n  line two\n", "block: short\n"),
    );
}

#[test]
fn append_matches_each_list_style() {
    check(
        DOC,
        Op::Append {
            key: "tags".into(),
            item: s("c"),
        },
        &DOC.replace(
            "  - \"b\"   # item comment\n",
            "  - \"b\"   # item comment\n  - c\n",
        ),
    );
    check(
        DOC,
        Op::Append {
            key: "topics".into(),
            item: s("z"),
        },
        &DOC.replace("- y\n", "- y\n- z\n"),
    );
    check(
        DOC,
        Op::Append {
            key: "flow".into(),
            item: s("x, y"),
        },
        &DOC.replace("[1, two]", "[1, two, \"x, y\"]"),
    );
    check(
        DOC,
        Op::Append {
            key: "empty".into(),
            item: s("e"),
        },
        &DOC.replace("empty:\n", "empty:\n  - e\n"),
    );
}

#[test]
fn remove_items() {
    check(
        DOC,
        Op::RemoveItem {
            key: "tags".into(),
            index: 0,
        },
        &DOC.replace("  - a\n", ""),
    );
    check(
        DOC,
        Op::RemoveItem {
            key: "flow".into(),
            index: 0,
        },
        &DOC.replace("[1, two]", "[two]"),
    );
    check(
        DOC,
        Op::RemoveItem {
            key: "flow".into(),
            index: 1,
        },
        &DOC.replace("[1, two]", "[1]"),
    );
    let one = "---\ntags:\n  - only\n---\n";
    check(
        one,
        Op::RemoveItem {
            key: "tags".into(),
            index: 0,
        },
        "---\ntags: []\n---\n",
    );
}

#[test]
fn remove_and_rename() {
    check(
        DOC,
        Op::Remove {
            key: "topics".into(),
        },
        &DOC.replace("topics:\n- x\n- y\n", ""),
    );
    check(
        DOC,
        Op::Remove {
            key: "block".into(),
        },
        &DOC.replace("block: |\n  line one\n  line two\n\n", ""),
    );
    check(
        DOC,
        Op::Rename {
            from: "note".into(),
            to: "remark".into(),
        },
        &DOC.replace("note:", "remark:"),
    );
    assert_eq!(
        edit(
            DOC,
            &Op::Rename {
                from: "note".into(),
                to: "after".into()
            }
        ),
        Err(Error::AlreadyExists("after".into()))
    );
}

#[test]
fn creates_frontmatter() {
    check("# Hi\n", set("a", Value::Int(1)), "---\na: 1\n---\n# Hi\n");
    check(
        "\u{feff}# Hi\r\n",
        set("a", Value::Int(1)),
        "\u{feff}---\r\na: 1\r\n---\r\n# Hi\r\n",
    );
    check("---\n---\nbody", set("a", s("x")), "---\na: x\n---\nbody");
}

#[test]
fn crlf_is_preserved() {
    let doc = "---\r\ntags:\r\n  - a\r\nt: x\r\n---\r\nbody\r\n";
    check(
        doc,
        Op::Append {
            key: "tags".into(),
            item: s("b"),
        },
        "---\r\ntags:\r\n  - a\r\n  - b\r\nt: x\r\n---\r\nbody\r\n",
    );
    check(
        doc,
        set("t", s("why")),
        "---\r\ntags:\r\n  - a\r\nt: why\r\n---\r\nbody\r\n",
    );
    check(
        doc,
        Op::Remove { key: "tags".into() },
        "---\r\nt: x\r\n---\r\nbody\r\n",
    );
}

#[test]
fn multiline_plain_scalar() {
    let doc =
        "---\nsubtitle: How disciplined structure turns\n  into lasting creation.\nnext: 1\n---\n";
    check(
        doc,
        set("subtitle", s("Short")),
        "---\nsubtitle: Short\nnext: 1\n---\n",
    );
    check(
        doc,
        Op::Remove {
            key: "subtitle".into(),
        },
        "---\nnext: 1\n---\n",
    );
}

#[test]
fn refuses_unsupported() {
    let doc = "---\na: &x foo\nb: *x\nc: !!str 12\nd: 1\nd: 2\n---\n";
    assert!(matches!(
        edit(doc, &set("a", s("v"))),
        Err(Error::Unsupported(_))
    ));
    assert!(matches!(
        edit(doc, &set("c", s("v"))),
        Err(Error::Unsupported(_))
    ));
    assert!(matches!(
        edit(doc, &set("d", s("v"))),
        Err(Error::Unsupported(_))
    ));
    // Aliases themselves may be replaced.
    assert!(edit(doc, &set("b", s("v"))).is_ok());
    assert!(matches!(
        edit("---\n- a\n---\n", &set("a", s("v"))),
        Err(Error::Unsupported(_))
    ));
    assert_eq!(
        edit("---\na: 1\n", &set("a", s("v"))),
        Err(Error::Unterminated)
    );
    assert!(matches!(
        edit("---\na: [1\n---\n", &set("a", s("v"))),
        Err(Error::Syntax { .. })
    ));
}

#[test]
fn type_errors() {
    assert!(matches!(
        edit(
            DOC,
            &Op::Append {
                key: "title".into(),
                item: s("x")
            }
        ),
        Err(Error::TypeMismatch { .. })
    ));
    assert!(matches!(
        edit(
            DOC,
            &Op::RemoveItem {
                key: "tags".into(),
                index: 5
            }
        ),
        Err(Error::IndexOutOfRange { .. })
    ));
    assert!(matches!(
        edit(DOC, &Op::Remove { key: "nope".into() }),
        Err(Error::NotFound(_))
    ));
}

#[test]
fn append_after_empty_item() {
    let doc = "---\na:\n  - x\n  -\nb: 1\n---\n";
    check(
        doc,
        Op::Append {
            key: "a".into(),
            item: s("why"),
        },
        "---\na:\n  - x\n  -\n  - why\nb: 1\n---\n",
    );
}
