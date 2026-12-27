    use super::*;
    use proto::program::{eval, validate, EvalInputs, Op, WireProgram, MAX_OPS};
    use proto::scene::{WireBehavior, MAX_NODES};

    // window(1) -> row(2) -> [left(3), divider(4), right(5)]
    fn demo_scene() -> SceneBuilder {
        let mut s = SceneBuilder::new();
        s.node(NodeSpec::new(1, NO_NODE).size(Len::px(800.0), Len::px(600.0)))
            .node(NodeSpec::new(2, 1).size(Len::px(800.0), Len::px(600.0)).row())
            .node(NodeSpec::new(3, 2).width(Len::px(300.0)).color([0.3, 0.4, 0.9, 1.0]))
            .node(NodeSpec::new(4, 2).width(Len::px(8.0)).hit())
            .node(NodeSpec::new(5, 2).grow(1.0));
        s
    }

    fn divider_behavior() -> Result<WireBehavior, SdkError> {
        on_drag(1, 4)
            .button(Button::Left)
            .lease(2)
            .cancel_on_escape()
            .on_end(End::RelayoutAndRelease)
            .record(|g| {
                let w = (g.start(3, Prop::Width) + g.pointer_dx())
                    .clamp(120.0, g.read(2, RectField::W) - 120.0)
                    .snap(8.0);
                g.set(3, Prop::Width, w);
            })
    }

    fn run(p: &WireProgram, dx: f32) -> f32 {
        let mut regs = [0.0f32; MAX_OPS];
        let inp = EvalInputs { pointer_dx: dx, ..Default::default() };
        // start(3.width) = 300, read(2.w) = 800
        eval(p, &inp, &[300.0], &[800.0], &mut regs);
        regs[p.outputs()[0].src as usize]
    }

    #[test]
    fn recorded_divider_computes_the_expected_widths() {
        let b = divider_behavior().unwrap();
        assert_eq!(b.program.n_instrs, 9);
        assert_eq!((b.program.n_starts, b.program.n_reads, b.program.n_outputs), (1, 1, 1));
        assert_eq!(run(&b.program, -500.0), 120.0); // clamped to the minimum
        assert_eq!(run(&b.program, 57.0), 360.0); // 357 snaps to a multiple of 8
        assert_eq!(run(&b.program, 9000.0), 680.0); // row width 800 - 120
    }

    #[test]
    fn recorded_program_validates() {
        let b = divider_behavior().unwrap();
        assert_eq!(validate(&b.program, &|n| n == 2 || n == 3), Ok(()));
    }

    #[test]
    fn constants_and_table_entries_are_deduplicated() {
        let p = Gesture::record(|g| {
            let a = g.start(3, Prop::Width) + g.start(3, Prop::Width) + 5.0 + 5.0;
            g.set(3, Prop::Width, a);
        })
        .unwrap();
        assert_eq!(p.n_starts, 1);
        let consts = p.instrs().iter().filter(|i| i.op == Op::Const as u8).count();
        assert_eq!(consts, 1);
    }

    #[test]
    fn mixed_operand_orders_work() {
        let p = Gesture::record(|g| {
            let v = 10.0 - g.pointer_dx() * 2.0;
            g.set(3, Prop::Width, -v);
        })
        .unwrap();
        let mut regs = [0.0f32; MAX_OPS];
        eval(&p, &EvalInputs { pointer_dx: 3.0, ..Default::default() }, &[], &[], &mut regs);
        assert_eq!(regs[p.outputs()[0].src as usize], -4.0); // -(10 - 3*2)
    }

    #[test]
    fn too_many_instructions_is_an_error_not_a_panic() {
        let r = Gesture::record(|g| {
            let mut v = g.pointer_dx();
            for _ in 0..100 {
                v = v + 1.0 + g.pointer_dy();
            }
            g.set(3, Prop::Width, v);
        });
        assert_eq!(r.err(), Some(Reject::BadCounts));
        // and the thread-local tape is clean again afterwards
        assert!(Gesture::record(|g| g.set(3, Prop::Width, 1.0)).is_ok());
    }

    #[test]
    #[should_panic(expected = "outside Gesture::record")]
    fn using_a_sym_after_recording_panics() {
        let mut leaked = None;
        let _ = Gesture::record(|g| {
            leaked = Some(g.konst(1.0));
            g.set(3, Prop::Width, 1.0);
        });
        let _ = leaked.unwrap() + 1.0;
    }

    #[test]
    fn freeze_modes_are_encoded_on_the_wire() {
        use proto::scene::{FREEZE_INTERIOR, FREEZE_SIZES};
        let mut s = SceneBuilder::new();
        s.node(NodeSpec::new(1, NO_NODE)).node(NodeSpec::new(2, 1).freeze(Freeze::Sizes));
        let snap = s.finish().unwrap();
        assert_eq!((snap.nodes[0].freeze, snap.nodes[1].freeze), (FREEZE_INTERIOR, FREEZE_SIZES));
    }

    #[test]
    fn scene_builder_validates_like_the_daemon() {
        let mut s = demo_scene();
        s.behavior(divider_behavior().unwrap());
        let snap = s.finish().unwrap();
        assert_eq!((snap.n_nodes, snap.n_behaviors), (5, 1));

        // behavior that writes a node outside its lease root
        let mut s = demo_scene();
        let b = on_drag(7, 4).lease(2).record(|g| g.set(1, Prop::Width, 1.0)).unwrap();
        s.behavior(b);
        assert_eq!(
            s.finish().err(),
            Some(SdkError::Behavior(7, BehaviorReject::Program(Reject::OutsideScope(1))))
        );

        // duplicate node ids
        let mut s = demo_scene();
        s.node(NodeSpec::new(3, 2));
        assert_eq!(s.finish().err(), Some(SdkError::Scene(SnapReject::DuplicateId(3))));

        // too many nodes
        let mut s = SceneBuilder::new();
        for i in 0..=MAX_NODES as u32 {
            s.node(NodeSpec::new(i, if i == 0 { NO_NODE } else { 0 }));
        }
        assert_eq!(s.finish().err(), Some(SdkError::TooManyNodes));
    }
