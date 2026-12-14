//! Heddle mid-level IR: a Scratch block graph with typed values.
//!
//! [`ProjectIr`] is one `project.json` in a form a pass can rewrite. Blocks are addressed
//! by their Scratch id, every input is a [`ValueRef`] — a [`Literal`] or a reference to
//! another block — and every field is a [`Field`]. No signature in this crate names a
//! `serde_json` type except the conversion module, so a pass cannot start depending on the
//! shape of an input array.
//!
//! Reading is fallible ([`ProjectIr::from_project`]) because an encoding the IR cannot
//! represent is reported rather than approximated. Writing is total
//! ([`ProjectIr::to_project`]) and preserves ids, order and bytes, which is what lets the
//! source map keep pointing at the same blocks across an optimization pass.
//!
//! The source map ([`SourceMap`]) rides along as a side table on [`ProjectIr`]: the wire
//! format has nowhere to store a span, so it is empty on the way in, ignored on the way out,
//! and carried through a pass so a pass that creates a block can attach where it came from.
//!
//! The design follows ADR-0003 (MIR models Scratch: a graph of blocks with `next` and input
//! edges, not SSA) and ADR-0006 (the concrete representation and why it mirrors the wire
//! format).

mod convert;
mod model;
mod source;
mod validate;

pub use model::{
    Block, Costume, Field, Id, ListDef, Literal, Meta, NumberKind, ProjectIr, Script, TargetIr,
    TargetProps, Value, ValueRef, Variable,
};
pub use source::{SourceMap, SourceSpan};
pub use validate::IrDiagnostic;

pub mod ids;

#[cfg(test)]
mod tests {
    use heddle_sb3::{Block as Sb3Block, Project as Sb3Project, Sb3, Target as Sb3Target};
    use serde_json::{Value as JsonValue, json};

    use crate::model::{
        Block, Field, Literal, NumberKind, ProjectIr, Script, Value, ValueRef, Variable,
    };

    /// A stage, plus a `Cat` sprite whose one script is a green-flag hat with `inputs`.
    fn sprite_with(inputs: &[(&str, JsonValue)]) -> Sb3Project {
        let mut hat = Sb3Block::hat("event_whenflagclicked", 0, 0);
        for (slot, value) in inputs {
            hat.inputs.insert((*slot).to_owned(), value.clone());
        }

        let mut sprite = Sb3Target::sprite("Cat", 1);
        sprite.blocks.insert("root".to_owned(), hat);

        Sb3Project {
            targets: vec![Sb3Target::stage(), sprite],
            ..Sb3Project::default()
        }
    }

    fn ir_with_one_block() -> ProjectIr {
        ProjectIr::from_project(&sprite_with(&[])).expect("converts")
    }

    #[track_caller]
    fn assert_round_trip(project: &Sb3Project) {
        let ir = ProjectIr::from_project(project)
            .unwrap_or_else(|errors| panic!("the project was rejected: {errors:?}"));
        assert_eq!(&ir.to_project(), project, "the project did not round-trip");
    }

    #[test]
    fn a_minimal_project_round_trips() {
        let sb3 = Sb3::minimal();
        let ir = ProjectIr::from_project(&sb3.project).expect("converts");
        assert!(ir.validate().is_empty(), "{:?}", ir.validate());
        assert_eq!(ir.to_project(), sb3.project);
        assert_eq!(ir.block_count(), 0);
        assert_eq!(ir.targets.len(), 2);
        assert!(ir.targets[0].is_stage);
        assert_eq!(ir.targets[1].name, "Sprite1");
    }

    #[test]
    fn the_input_shapes_decode_and_round_trip() {
        let project = sprite_with(&[
            ("NUM", json!([1, [4, "2"]])),
            ("TEXT", json!([1, [10, "hi"]])),
            ("BROADCAST", json!([1, [11, "start", "b1"]])),
            ("MENU", json!([1, "m1"])),
            ("BLOCK", json!([2, "r1"])),
            ("RUNNING", json!([3, "r1", [4, "0"]])),
        ]);

        let ir = ProjectIr::from_project(&project).expect("converts");
        let block = ir.targets[1].blocks.get("root").expect("the hat");

        assert_eq!(
            block.inputs["NUM"],
            ValueRef::Literal(Literal::Number {
                value: 2.0,
                kind: NumberKind::Plain,
            })
        );
        assert_eq!(
            block.inputs["TEXT"],
            ValueRef::Literal(Literal::Text("hi".to_owned()))
        );
        assert_eq!(
            block.inputs["BROADCAST"],
            ValueRef::Literal(Literal::Broadcast {
                name: "start".to_owned(),
                id: "b1".to_owned(),
            })
        );
        assert_eq!(block.inputs["MENU"], ValueRef::Menu("m1".to_owned()));
        assert_eq!(block.inputs["BLOCK"], ValueRef::Block("r1".to_owned()));
        assert_eq!(
            block.inputs["RUNNING"],
            ValueRef::Shadowed {
                block: "r1".to_owned(),
                shadow: Literal::Number {
                    value: 0.0,
                    kind: NumberKind::Plain,
                },
            }
        );
        assert_eq!(block.inputs["MENU"].block().map(String::as_str), Some("m1"));
        assert_eq!(block.inputs["NUM"].block(), None);

        assert_round_trip(&project);
    }

    #[test]
    fn every_numeric_primitive_code_survives() {
        let codes = [4, 5, 6, 7, 8];
        let slots = ["A", "B", "C", "D", "E"];
        let inputs: Vec<(&str, JsonValue)> = slots
            .iter()
            .zip(codes)
            .map(|(slot, code)| (*slot, json!([1, [code, "1"]])))
            .collect();
        let project = sprite_with(&inputs);

        let ir = ProjectIr::from_project(&project).expect("converts");
        let expected = [
            NumberKind::Plain,
            NumberKind::Positive,
            NumberKind::PositiveInteger,
            NumberKind::Integer,
            NumberKind::Angle,
        ];
        for (slot, kind) in slots.iter().zip(expected) {
            match &ir.targets[1].blocks["root"].inputs[*slot] {
                ValueRef::Literal(Literal::Number {
                    value,
                    kind: decoded,
                }) => {
                    assert_eq!(*value, 1.0);
                    assert_eq!(*decoded, kind);
                }
                other => panic!("{slot}: {other:?}"),
            }
        }
        assert_eq!(NumberKind::Positive.code(), 5);

        assert_round_trip(&project);
    }

    #[test]
    fn every_field_shape_round_trips() {
        let mut block = Sb3Block::hat("data_setvariableto", 0, 0);
        block.fields.insert("PLAIN".to_owned(), json!(["abs"]));
        block
            .fields
            .insert("NULL".to_owned(), json!(["backdrop1", JsonValue::Null]));
        block.fields.insert("BOUND".to_owned(), json!(["x", "v1"]));

        let mut sprite = Sb3Target::sprite("Cat", 1);
        sprite.blocks.insert("root".to_owned(), block);
        let project = Sb3Project {
            targets: vec![Sb3Target::stage(), sprite],
            ..Sb3Project::default()
        };

        let ir = ProjectIr::from_project(&project).expect("converts");
        let fields = &ir.targets[1].blocks["root"].fields;
        assert_eq!(fields["PLAIN"], Field::Value("abs".to_owned()));
        assert_eq!(fields["NULL"], Field::NullValue("backdrop1".to_owned()));
        assert_eq!(
            fields["BOUND"],
            Field::Bound {
                value: "x".to_owned(),
                id: "v1".to_owned(),
            }
        );
        assert_eq!(fields["BOUND"].text(), "x");

        assert_round_trip(&project);
    }

    #[test]
    fn an_unsupported_primitive_is_reported_with_its_slot() {
        let project = sprite_with(&[("A", json!([1, [99, "x"]]))]);
        let errors = ProjectIr::from_project(&project).expect_err("must be rejected");

        assert_eq!(errors[0].target, "Cat");
        assert_eq!(errors[0].block.as_deref(), Some("root"));
        assert!(
            errors[0].message.contains("unsupported primitive type 99"),
            "{}",
            errors[0].message
        );
        assert_eq!(
            errors[0].to_string(),
            "Cat: block root: input A: unsupported primitive type 99"
        );
    }

    #[test]
    fn an_unsupported_input_shape_is_reported() {
        let project = sprite_with(&[("A", json!([4, "x"]))]);
        let errors = ProjectIr::from_project(&project).expect_err("must be rejected");
        assert!(
            errors[0].message.contains("unsupported input shape 4"),
            "{errors:?}"
        );

        let project = sprite_with(&[("A", json!([2]))]);
        let errors = ProjectIr::from_project(&project).expect_err("must be rejected");
        assert!(errors[0].message.contains("expected 2"), "{errors:?}");
    }

    #[test]
    fn a_number_primitive_that_is_not_a_number_is_reported() {
        let project = sprite_with(&[("A", json!([1, [4, "abc"]]))]);
        let errors = ProjectIr::from_project(&project).expect_err("must be rejected");
        assert!(
            errors[0].message.contains("`abc` is not a number"),
            "{errors:?}"
        );
    }

    #[test]
    fn a_field_that_is_not_a_pair_is_reported() {
        let mut block = Sb3Block::hat("data_setvariableto", 0, 0);
        block
            .fields
            .insert("BAD".to_owned(), json!(["a", "b", "c"]));

        let mut sprite = Sb3Target::sprite("Cat", 1);
        sprite.blocks.insert("root".to_owned(), block);
        let project = Sb3Project {
            targets: vec![Sb3Target::stage(), sprite],
            ..Sb3Project::default()
        };

        let errors = ProjectIr::from_project(&project).expect_err("must be rejected");
        assert!(errors[0].message.contains("3 elements"), "{errors:?}");
    }

    #[test]
    fn the_encoding_matches_the_emitters_input_helpers() {
        use heddle_sb3::input;

        assert_eq!(
            ValueRef::Literal(Literal::Number {
                value: 2.0,
                kind: NumberKind::Plain,
            })
            .to_json(),
            input::number(2.0)
        );
        assert_eq!(
            ValueRef::Literal(Literal::Text("hi".to_owned())).to_json(),
            input::text("hi")
        );
        assert_eq!(ValueRef::Menu("m1".to_owned()).to_json(), input::menu("m1"));
        assert_eq!(
            ValueRef::Block("r1".to_owned()).to_json(),
            input::block("r1")
        );
        assert_eq!(
            ValueRef::Shadowed {
                block: "r1".to_owned(),
                shadow: Literal::Number {
                    value: 0.0,
                    kind: NumberKind::Plain,
                },
            }
            .to_json(),
            input::over_number("r1")
        );
        assert_eq!(
            ValueRef::Literal(Literal::Broadcast {
                name: "start".to_owned(),
                id: "b1".to_owned(),
            })
            .to_json(),
            input::broadcast("start", "b1")
        );
        assert_eq!(
            Field::Bound {
                value: "x".to_owned(),
                id: "v1".to_owned(),
            }
            .to_json(),
            json!(["x", "v1"])
        );
        assert_eq!(Field::Value("abs".to_owned()).to_json(), json!(["abs"]));
        assert_eq!(
            Field::NullValue("backdrop1".to_owned()).to_json(),
            json!(["backdrop1", JsonValue::Null])
        );
    }

    #[test]
    fn values_keep_integers_and_floats_apart() {
        let project = sprite_with(&[]);
        let mut ir = ProjectIr::from_project(&project).expect("converts");
        ir.targets[0].variables.insert(
            "v1".to_owned(),
            Variable {
                name: "x".to_owned(),
                value: Value::Int(1),
            },
        );
        assert_eq!(ir.to_project().targets[0].variables["v1"].1, json!(1));

        let mut ir = ProjectIr::from_project(&project).expect("converts");
        ir.targets[0].variables.insert(
            "v1".to_owned(),
            Variable {
                name: "y".to_owned(),
                value: Value::Float(1.5),
            },
        );
        assert_eq!(ir.to_project().targets[0].variables["v1"].1, json!(1.5));
    }

    #[test]
    fn the_default_meta_matches_the_writer() {
        assert_eq!(
            ProjectIr::default().to_project().meta,
            Sb3Project::default().meta
        );
    }

    #[test]
    fn scripts_are_ordered_by_canvas_position() {
        let high = Sb3Block::hat("event_whenkeypressed", 10, 400);
        let low = Sb3Block::hat("event_whenbroadcastreceived", 0, 0);

        let mut sprite = Sb3Target::sprite("Cat", 1);
        sprite.blocks.insert("low".to_owned(), low);
        sprite.blocks.insert("high".to_owned(), high);
        let project = Sb3Project {
            targets: vec![Sb3Target::stage(), sprite],
            ..Sb3Project::default()
        };

        let ir = ProjectIr::from_project(&project).expect("converts");
        let order: Vec<&str> = ir.targets[1]
            .scripts
            .iter()
            .map(|script| script.root.as_str())
            .collect();
        assert_eq!(order, ["low", "high"]);
        assert_eq!(ir.targets[1].scripts[0].y, Some(0));
        assert_eq!(ir.targets[1].scripts[1].y, Some(400));

        assert_round_trip(&project);
    }

    #[test]
    fn a_script_is_the_top_level_block_only() {
        let mut hat = Sb3Block::hat("event_whenflagclicked", 0, 0);
        let mut child = Sb3Block::new("motion_movesteps");
        child.parent = Some("root".to_owned());
        hat.next = Some("child".to_owned());

        let mut sprite = Sb3Target::sprite("Cat", 1);
        sprite.blocks.insert("root".to_owned(), hat);
        sprite.blocks.insert("child".to_owned(), child);
        let project = Sb3Project {
            targets: vec![Sb3Target::stage(), sprite],
            ..Sb3Project::default()
        };

        let ir = ProjectIr::from_project(&project).expect("converts");
        assert_eq!(ir.targets[1].scripts.len(), 1);
        assert_eq!(ir.targets[1].scripts[0].root, "root");
        assert!(ir.validate().is_empty(), "{:?}", ir.validate());

        assert_round_trip(&project);
    }

    #[test]
    fn validate_finds_a_dangling_next() {
        let mut ir = ir_with_one_block();
        ir.targets[1].blocks.get_mut("root").expect("the hat").next = Some("gone".to_owned());

        let diagnostics = ir.validate();
        assert_eq!(diagnostics.len(), 1, "{diagnostics:?}");
        assert_eq!(diagnostics[0].block.as_deref(), Some("root"));
        assert!(
            diagnostics[0].message.contains("block gone"),
            "{diagnostics:?}"
        );
    }

    #[test]
    fn validate_finds_an_unreachable_block() {
        let mut ir = ir_with_one_block();
        ir.targets[1]
            .blocks
            .insert("orphan".to_owned(), Block::new("looks_say"));

        let diagnostics = ir.validate();
        assert_eq!(diagnostics.len(), 1, "{diagnostics:?}");
        assert_eq!(diagnostics[0].block.as_deref(), Some("orphan"));
        assert!(
            diagnostics[0].message.contains("no script reaches"),
            "{diagnostics:?}"
        );
    }

    #[test]
    fn validate_rejects_a_parent_that_does_not_name_the_block() {
        let mut ir = ir_with_one_block();
        ir.targets[1]
            .blocks
            .insert("other".to_owned(), Block::new("looks_say"));
        ir.targets[1]
            .blocks
            .get_mut("other")
            .expect("inserted")
            .parent = Some("root".to_owned());

        let diagnostics = ir.validate();
        assert!(
            diagnostics
                .iter()
                .any(|diagnostic| diagnostic.message.contains("does not name this block")),
            "{diagnostics:?}"
        );

        let mut ir = ir_with_one_block();
        ir.targets[1]
            .blocks
            .get_mut("root")
            .expect("the hat")
            .parent = Some("gone".to_owned());
        let diagnostics = ir.validate();
        assert!(
            diagnostics
                .iter()
                .any(|diagnostic| diagnostic.message.contains("which does not exist")),
            "{diagnostics:?}"
        );
    }

    #[test]
    fn validate_finds_two_scripts_sharing_a_root() {
        let mut ir = ir_with_one_block();
        ir.targets[1].scripts.push(Script {
            root: "root".to_owned(),
            x: Some(0),
            y: Some(0),
        });

        let diagnostics = ir.validate();
        assert_eq!(diagnostics.len(), 1, "{diagnostics:?}");
        assert!(
            diagnostics[0].message.contains("two scripts share a root"),
            "{diagnostics:?}"
        );
    }

    #[test]
    fn the_target_constructors_match_the_sb3_defaults() {
        // An emitter that builds the IR directly must write the same project.json the sb3
        // constructors did, or the move would change every build's bytes.
        assert_eq!(crate::TargetIr::stage().to_target(), Sb3Target::stage());
        assert_eq!(
            crate::TargetIr::sprite("Cat", 3).to_target(),
            Sb3Target::sprite("Cat", 3)
        );
    }
}
