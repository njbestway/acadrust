//! P0-2: dynamic-block evaluation (`CadDocument::evaluate_dynamic_block`).
//!
//! Programmatically built fixtures: a definition block carrying an
//! ACAD_ENHANCEDBLOCK evaluation graph with parameter/action objects, and an
//! INSERT referencing the definition directly. Covers visibility states
//! (default / override / saved cache), Move / Rotate / Scale / Flip / Stretch,
//! chained and cyclic actions, unsupported-action reporting, and the opt-in
//! EXPLODE integration with fallback.

use std::collections::HashMap;
use std::io::Cursor;

use acadrust::document::DynamicEvalReport;
use acadrust::entities::{Block, BlockEnd, Circle, Insert, Line, LwPolyline, LwVertex};
use acadrust::objects::{
    BlockAction, BlockActionOffsets, BlockActionWithBasePoint, BlockArrayAction,
    BlockBasePointAction, BlockConstraintParameter, BlockElement, BlockEvalExpression,
    BlockEvaluationGraph, BlockEvaluationNode, BlockEvalValue, BlockFlipAction,
    BlockFlipParameter, BlockLinearConstraintParameter, BlockLinearParameter,
    BlockLookupAction, BlockLookupColumn, BlockLookupParameter, BlockMoveAction,
    BlockOnePointParameter, BlockParameter, BlockPointParameter, BlockPolarParameter,
    BlockPolarStretchAction, BlockRotationParameter,
    BlockStretchAction, BlockStretchHandle, BlockTwoPointParameter, BlockUserParameter,
    BlockVisibilityParameter,
    BlockVisibilityState, BlockXYParameter, Dictionary, DynamicBlockData, DynamicBlockObject,
    ObjectType, XRecord, XRecordEntry, XRecordValue,
};
use acadrust::tables::BlockRecord;
use acadrust::types::{Handle, Vector2, Vector3};
use acadrust::{CadDocument, DwgReader, DxfReader, DxfWriter, EntityType};

// ── fixture helpers ──────────────────────────────────────────────

/// Definition block "DEF" with Block/BlockEnd markers and an extension
/// dictionary ready to receive the ACAD_ENHANCEDBLOCK graph.
fn definition_fixture() -> (CadDocument, Handle, Handle) {
    let mut doc = CadDocument::new();
    let mut record = BlockRecord::new("DEF");
    record.handle = doc.allocate_handle();
    let def = record.handle;
    doc.block_records.add(record).unwrap();
    let mut marker = Block::new("DEF", Vector3::ZERO);
    marker.common.owner_handle = def;
    let marker_handle = doc.add_entity(EntityType::Block(marker)).unwrap();
    let mut end = BlockEnd::new();
    end.common.owner_handle = def;
    let end_handle = doc.add_entity(EntityType::BlockEnd(end)).unwrap();
    let record = doc.block_records.get_mut("DEF").unwrap();
    record.block_entity_handle = marker_handle;
    record.block_end_handle = end_handle;

    let xdict = doc.allocate_handle();
    let mut dictionary = Dictionary::new();
    dictionary.handle = xdict;
    dictionary.owner = def;
    doc.objects.insert(xdict, ObjectType::Dictionary(dictionary));
    (doc, def, xdict)
}

fn add_line(doc: &mut CadDocument, def: Handle, a: Vector3, b: Vector3) -> Handle {
    let mut line = Line::from_points(a, b);
    line.common.owner_handle = def;
    doc.add_entity(EntityType::Line(line)).unwrap()
}

fn add_object(doc: &mut CadDocument, owner: Handle, data: DynamicBlockData) -> Handle {
    let handle = doc.allocate_handle();
    let mut object = DynamicBlockObject::new("DYN", "AcDbDynamic");
    object.handle = handle;
    object.owner = owner;
    object.data = data;
    doc.objects.insert(handle, ObjectType::DynamicBlock(object));
    handle
}

fn install_graph(doc: &mut CadDocument, xdict: Handle, expressions: &[Handle]) {
    let nodes = expressions
        .iter()
        .enumerate()
        .map(|(index, handle)| BlockEvaluationNode {
            id: index as i32,
            expression: *handle,
            ..Default::default()
        })
        .collect();
    let count = expressions.len() as i32;
    let graph = BlockEvaluationGraph {
        first_node_id: count,
        first_node_id_copy: count,
        nodes,
        edges: Vec::new(),
    };
    let graph_handle = add_object(doc, xdict, DynamicBlockData::EvaluationGraph(graph));
    if let Some(ObjectType::Dictionary(dictionary)) = doc.objects.get_mut(&xdict) {
        dictionary.add_entry("ACAD_ENHANCEDBLOCK", graph_handle);
    }
}

fn two_point(base: Vector3, end: Vector3, node_id: i32, name: &str) -> BlockTwoPointParameter {
    BlockTwoPointParameter {
        parameter: BlockParameter {
            element: BlockElement {
                name: name.into(),
                eval: BlockEvalExpression {
                    node_id,
                    ..Default::default()
                },
                ..Default::default()
            },
            ..Default::default()
        },
        definition_base_point: base,
        definition_end_point: end,
        ..Default::default()
    }
}

fn one_point(point: Vector3, node_id: i32, name: &str) -> BlockOnePointParameter {
    BlockOnePointParameter {
        parameter: BlockParameter {
            element: BlockElement {
                name: name.into(),
                eval: BlockEvalExpression {
                    node_id,
                    ..Default::default()
                },
                ..Default::default()
            },
            ..Default::default()
        },
        definition_point: point,
        ..Default::default()
    }
}

fn add_visibility(
    doc: &mut CadDocument,
    xdict: Handle,
    node_id: i32,
    name: &str,
    all_blocks: Vec<Handle>,
    states: Vec<(&str, Vec<Handle>)>,
) -> Handle {
    let handle = doc.allocate_handle();
    let value = BlockVisibilityParameter {
        handle,
        owner: xdict,
        eval_node_id: node_id,
        name: name.into(),
        all_blocks,
        states: states
            .into_iter()
            .map(|(state_name, visible)| BlockVisibilityState {
                name: state_name.into(),
                visible_blocks: visible,
                visible_params: Vec::new(),
            })
            .collect(),
        ..Default::default()
    };
    let mut object =
        DynamicBlockObject::new("BLOCKVISIBILITYPARAMETER", "AcDbBlockVisibilityParameter");
    object.handle = handle;
    object.owner = xdict;
    object.data = DynamicBlockData::VisibilityParameter(value);
    doc.objects.insert(handle, ObjectType::DynamicBlock(object));
    handle
}

fn add_linear(
    doc: &mut CadDocument,
    xdict: Handle,
    node_id: i32,
    name: &str,
    base: Vector3,
    end: Vector3,
) -> Handle {
    let value = BlockLinearParameter {
        parameter: two_point(base, end, node_id, name),
        distance_name: name.into(),
        distance: (end - base).length(),
        ..Default::default()
    };
    add_object(doc, xdict, DynamicBlockData::LinearParameter(value))
}

fn add_point_param(
    doc: &mut CadDocument,
    xdict: Handle,
    node_id: i32,
    name: &str,
    point: Vector3,
) -> Handle {
    let value = BlockPointParameter {
        parameter: one_point(point, node_id, name),
        position_name: name.into(),
        ..Default::default()
    };
    add_object(doc, xdict, DynamicBlockData::PointParameter(value))
}

fn add_rotation(
    doc: &mut CadDocument,
    xdict: Handle,
    node_id: i32,
    name: &str,
) -> Handle {
    let value = BlockRotationParameter {
        parameter: two_point(Vector3::ZERO, Vector3::new(1.0, 0.0, 0.0), node_id, name),
        definition_base_angle_point: Vector3::new(1.0, 0.0, 0.0),
        angle_name: name.into(),
        ..Default::default()
    };
    add_object(doc, xdict, DynamicBlockData::RotationParameter(value))
}

fn add_flip(doc: &mut CadDocument, xdict: Handle, node_id: i32, name: &str) -> Handle {
    let value = BlockFlipParameter {
        parameter: two_point(Vector3::ZERO, Vector3::new(1.0, 0.0, 0.0), node_id, name),
        flip_label: name.into(),
        ..Default::default()
    };
    add_object(doc, xdict, DynamicBlockData::FlipParameter(value))
}

fn action_element(name: &str, deps: Vec<Handle>) -> BlockAction {
    BlockAction {
        element: BlockElement {
            name: name.into(),
            ..Default::default()
        },
        dependencies: deps,
        ..Default::default()
    }
}

fn move_action(deps: Vec<Handle>, name: &str) -> DynamicBlockData {
    DynamicBlockData::MoveAction(BlockMoveAction {
        action: action_element(name, deps),
        offsets: BlockActionOffsets {
            distance_multiplier: 1.0,
            ..Default::default()
        },
        ..Default::default()
    })
}

fn base_point_action(deps: Vec<Handle>, base: Vector3, name: &str) -> BlockBasePointAction {
    BlockBasePointAction {
        action: BlockActionWithBasePoint {
            action: action_element(name, deps),
            base_point: base,
            ..Default::default()
        },
        connections: Vec::new(),
        dwg_tail_byte: 0,
    }
}

fn insert_def(doc: &mut CadDocument) -> Handle {
    doc.add_entity(EntityType::Insert(Insert::new("DEF", Vector3::ZERO)))
        .unwrap()
}

fn lines(evaluation: &[EntityType]) -> Vec<&Line> {
    evaluation
        .iter()
        .filter_map(|entity| match entity {
            EntityType::Line(line) => Some(line),
            _ => None,
        })
        .collect()
}

fn near(a: f64, b: f64) -> bool {
    (a - b).abs() < 1e-9
}

/// Saved visibility cache under the INSERT's extension dictionary chain.
fn attach_saved_visibility(doc: &mut CadDocument, insert: Handle, node_id: i32, state: &str) {
    let xdic = doc.allocate_handle();
    let level1 = doc.allocate_handle();
    let level2 = doc.allocate_handle();
    let level3 = doc.allocate_handle();
    let record_handle = doc.allocate_handle();
    let mut root = Dictionary::new();
    root.handle = xdic;
    root.owner = insert;
    root.add_entry("AcDbBlockRepresentation", level1);
    let mut first = Dictionary::new();
    first.handle = level1;
    first.owner = xdic;
    first.add_entry("AppDataCache", level2);
    let mut second = Dictionary::new();
    second.handle = level2;
    second.owner = level1;
    second.add_entry("ACAD_ENHANCEDBLOCKDATA", level3);
    let mut third = Dictionary::new();
    third.handle = level3;
    third.owner = level2;
    third.add_entry(&node_id.to_string(), record_handle);
    let record = XRecord {
        handle: record_handle,
        owner: level3,
        entries: vec![XRecordEntry::new(1, XRecordValue::String(state.into()))],
        entries_complete: true,
        ..Default::default()
    };
    doc.objects.insert(xdic, ObjectType::Dictionary(root));
    doc.objects.insert(level1, ObjectType::Dictionary(first));
    doc.objects.insert(level2, ObjectType::Dictionary(second));
    doc.objects.insert(level3, ObjectType::Dictionary(third));
    doc.objects.insert(record_handle, ObjectType::XRecord(record));
    doc.get_entity_mut(insert)
        .unwrap()
        .common_mut()
        .xdictionary_handle = Some(xdic);
}

/// Visibility fixture: two member lines, states A (line_a) / B (line_b).
fn visibility_fixture() -> (CadDocument, Handle, Handle, Handle) {
    let (mut doc, def, xdict) = definition_fixture();
    let line_a = add_line(&mut doc, def, Vector3::ZERO, Vector3::new(1.0, 0.0, 0.0));
    let line_b = add_line(&mut doc, def, Vector3::ZERO, Vector3::new(0.0, 1.0, 0.0));
    let param = add_visibility(
        &mut doc,
        xdict,
        1,
        "Visibility1",
        vec![line_a, line_b],
        vec![("A", vec![line_a]), ("B", vec![line_b])],
    );
    install_graph(&mut doc, xdict, &[param]);
    let insert = insert_def(&mut doc);
    (doc, insert, line_a, line_b)
}

// ── visibility ───────────────────────────────────────────────────

#[test]
fn visibility_default_state_filters_members() {
    let (doc, insert, line_a, line_b) = visibility_fixture();
    let evaluation = doc.evaluate_dynamic_block(insert, &[]).unwrap();
    assert_eq!(evaluation.report.visibility_state.as_deref(), Some("A"));
    let handles: Vec<Handle> = evaluation
        .entities
        .iter()
        .map(|entity| entity.common().handle)
        .collect();
    assert!(handles.contains(&line_a));
    assert!(!handles.contains(&line_b));
    assert!(evaluation.report.is_faithful());
}

#[test]
fn visibility_override_switches_state() {
    let (doc, insert, line_a, line_b) = visibility_fixture();
    let params = vec![("Visibility1".to_string(), acadrust::objects::BlockEvalValue::Text("B".into()))];
    let evaluation = doc.evaluate_dynamic_block(insert, &params).unwrap();
    assert_eq!(evaluation.report.visibility_state.as_deref(), Some("B"));
    let handles: Vec<Handle> = evaluation
        .entities
        .iter()
        .map(|entity| entity.common().handle)
        .collect();
    assert!(!handles.contains(&line_a));
    assert!(handles.contains(&line_b));
}

#[test]
fn visibility_saved_cache_selects_state() {
    let (mut doc, insert, line_a, line_b) = visibility_fixture();
    attach_saved_visibility(&mut doc, insert, 1, "B");
    let evaluation = doc.evaluate_dynamic_block(insert, &[]).unwrap();
    assert_eq!(evaluation.report.visibility_state.as_deref(), Some("B"));
    let handles: Vec<Handle> = evaluation
        .entities
        .iter()
        .map(|entity| entity.common().handle)
        .collect();
    assert!(!handles.contains(&line_a));
    assert!(handles.contains(&line_b));
    // An explicit override still wins over the saved cache.
    let params = vec![("Visibility1".to_string(), acadrust::objects::BlockEvalValue::Text("A".into()))];
    let evaluation = doc.evaluate_dynamic_block(insert, &params).unwrap();
    assert_eq!(evaluation.report.visibility_state.as_deref(), Some("A"));
}

// ── move / rotate / scale / flip ─────────────────────────────────

#[test]
fn move_action_point_parameter_translates() {
    let (mut doc, def, xdict) = definition_fixture();
    add_line(&mut doc, def, Vector3::ZERO, Vector3::new(1.0, 0.0, 0.0));
    let param = add_point_param(&mut doc, xdict, 1, "Position1", Vector3::ZERO);
    let action = add_object(&mut doc, xdict, move_action(vec![param], "Move1"));
    install_graph(&mut doc, xdict, &[param, action]);
    let insert = insert_def(&mut doc);

    let params = vec![(
        "Position1".to_string(),
        acadrust::objects::BlockEvalValue::Point([3.0, 4.0]),
    )];
    let evaluation = doc.evaluate_dynamic_block(insert, &params).unwrap();
    let line = lines(&evaluation.entities)[0];
    assert!(near(line.start.x, 3.0) && near(line.start.y, 4.0));
    assert!(near(line.end.x, 4.0) && near(line.end.y, 4.0));
    assert_eq!(evaluation.report.executed, vec!["Move1"]);
    assert_eq!(evaluation.report.whole_block_actions, 1);
}

#[test]
fn move_action_linear_parameter_along_direction() {
    let (mut doc, def, xdict) = definition_fixture();
    add_line(&mut doc, def, Vector3::ZERO, Vector3::new(1.0, 0.0, 0.0));
    // Parameter direction +Y, definition distance 1.
    let param = add_linear(
        &mut doc,
        xdict,
        1,
        "Distance1",
        Vector3::ZERO,
        Vector3::new(0.0, 1.0, 0.0),
    );
    let action = add_object(&mut doc, xdict, move_action(vec![param], "Move1"));
    install_graph(&mut doc, xdict, &[param, action]);
    let insert = insert_def(&mut doc);

    let params = vec![(
        "Distance1".to_string(),
        acadrust::objects::BlockEvalValue::Real(3.0),
    )];
    let evaluation = doc.evaluate_dynamic_block(insert, &params).unwrap();
    let line = lines(&evaluation.entities)[0];
    // Distance grew by 2 along +Y.
    assert!(near(line.start.x, 0.0) && near(line.start.y, 2.0));
    assert!(near(line.end.x, 1.0) && near(line.end.y, 2.0));
}

#[test]
fn rotate_action_about_base_point() {
    let (mut doc, def, xdict) = definition_fixture();
    add_line(&mut doc, def, Vector3::ZERO, Vector3::new(1.0, 0.0, 0.0));
    let param = add_rotation(&mut doc, xdict, 1, "Angle1");
    let action = add_object(
        &mut doc,
        xdict,
        DynamicBlockData::RotateAction(base_point_action(vec![param], Vector3::ZERO, "Rotate1")),
    );
    install_graph(&mut doc, xdict, &[param, action]);
    let insert = insert_def(&mut doc);

    let params = vec![(
        "Angle1".to_string(),
        acadrust::objects::BlockEvalValue::Real(std::f64::consts::FRAC_PI_2),
    )];
    let evaluation = doc.evaluate_dynamic_block(insert, &params).unwrap();
    let line = lines(&evaluation.entities)[0];
    assert!(near(line.start.x, 0.0) && near(line.start.y, 0.0));
    assert!(near(line.end.x, 0.0) && near(line.end.y, 1.0));
}

#[test]
fn scale_action_about_base_point() {
    let (mut doc, def, xdict) = definition_fixture();
    add_line(
        &mut doc,
        def,
        Vector3::new(1.0, 0.0, 0.0),
        Vector3::new(2.0, 0.0, 0.0),
    );
    let param = add_linear(
        &mut doc,
        xdict,
        1,
        "Distance1",
        Vector3::ZERO,
        Vector3::new(1.0, 0.0, 0.0),
    );
    let action = add_object(
        &mut doc,
        xdict,
        DynamicBlockData::ScaleAction(base_point_action(vec![param], Vector3::ZERO, "Scale1")),
    );
    install_graph(&mut doc, xdict, &[param, action]);
    let insert = insert_def(&mut doc);

    let params = vec![(
        "Distance1".to_string(),
        acadrust::objects::BlockEvalValue::Real(2.0),
    )];
    let evaluation = doc.evaluate_dynamic_block(insert, &params).unwrap();
    let line = lines(&evaluation.entities)[0];
    assert!(near(line.start.x, 2.0) && near(line.end.x, 4.0));
}

#[test]
fn flip_action_mirrors_across_line() {
    let (mut doc, def, xdict) = definition_fixture();
    add_line(
        &mut doc,
        def,
        Vector3::new(1.0, 2.0, 0.0),
        Vector3::new(3.0, 2.0, 0.0),
    );
    // Flip line = X axis (base (0,0) → end (1,0)).
    let param = add_flip(&mut doc, xdict, 1, "Flip1");
    let action = add_object(
        &mut doc,
        xdict,
        DynamicBlockData::FlipAction(BlockFlipAction {
            action: action_element("Flip1Action", vec![param]),
            ..Default::default()
        }),
    );
    install_graph(&mut doc, xdict, &[param, action]);
    let insert = insert_def(&mut doc);

    // Unflipped: geometry unchanged.
    let evaluation = doc.evaluate_dynamic_block(insert, &[]).unwrap();
    let line = lines(&evaluation.entities)[0];
    assert!(near(line.start.y, 2.0));

    let params = vec![(
        "Flip1".to_string(),
        acadrust::objects::BlockEvalValue::Short(1),
    )];
    let evaluation = doc.evaluate_dynamic_block(insert, &params).unwrap();
    let line = lines(&evaluation.entities)[0];
    assert!(near(line.start.x, 1.0) && near(line.start.y, -2.0));
    assert!(near(line.end.x, 3.0) && near(line.end.y, -2.0));
}

// ── stretch ──────────────────────────────────────────────────────

/// Polyline rectangle (0,0)-(4,1) plus a linear parameter along +X.
fn stretch_fixture() -> (CadDocument, Handle, Handle, Handle) {
    let (mut doc, def, xdict) = definition_fixture();
    let mut polyline = LwPolyline::new();
    polyline.vertices = vec![
        LwVertex::from_coords(0.0, 0.0),
        LwVertex::from_coords(4.0, 0.0),
        LwVertex::from_coords(4.0, 1.0),
        LwVertex::from_coords(0.0, 1.0),
    ];
    polyline.common.owner_handle = def;
    let polyline_handle = doc.add_entity(EntityType::LwPolyline(polyline)).unwrap();
    let param = add_linear(
        &mut doc,
        xdict,
        1,
        "Distance1",
        Vector3::ZERO,
        Vector3::new(1.0, 0.0, 0.0),
    );
    (doc, xdict, param, polyline_handle)
}

#[test]
fn stretch_frame_moves_only_inside_vertices() {
    let (mut doc, xdict, param, polyline_handle) = stretch_fixture();
    let action = add_object(
        &mut doc,
        xdict,
        DynamicBlockData::StretchAction(BlockStretchAction {
            action: action_element("Stretch1", vec![param]),
            points: vec![Vector2::new(3.0, -1.0), Vector2::new(5.0, 2.0)],
            handles: vec![BlockStretchHandle {
                handle: polyline_handle,
                indexes: Vec::new(),
            }],
            offsets: BlockActionOffsets {
                distance_multiplier: 1.0,
                ..Default::default()
            },
            ..Default::default()
        }),
    );
    install_graph(&mut doc, xdict, &[param, action]);
    let insert = insert_def(&mut doc);

    let params = vec![(
        "Distance1".to_string(),
        acadrust::objects::BlockEvalValue::Real(3.0),
    )];
    let evaluation = doc.evaluate_dynamic_block(insert, &params).unwrap();
    let polyline = evaluation
        .entities
        .iter()
        .find_map(|entity| match entity {
            EntityType::LwPolyline(polyline) => Some(polyline),
            _ => None,
        })
        .unwrap();
    // Frame x∈[3,5]: only the two x=4 vertices move +2 in X.
    assert!(near(polyline.vertices[0].location.x, 0.0));
    assert!(near(polyline.vertices[1].location.x, 6.0));
    assert!(near(polyline.vertices[2].location.x, 6.0));
    assert!(near(polyline.vertices[3].location.x, 0.0));
    assert!(near(polyline.vertices[1].location.y, 0.0));
}

#[test]
fn stretch_recorded_indexes_move_listed_points() {
    let (mut doc, def, xdict) = definition_fixture();
    let line_handle = add_line(
        &mut doc,
        def,
        Vector3::new(10.0, 0.0, 0.0),
        Vector3::new(20.0, 0.0, 0.0),
    );
    let param = add_linear(
        &mut doc,
        xdict,
        1,
        "Distance1",
        Vector3::ZERO,
        Vector3::new(1.0, 0.0, 0.0),
    );
    let action = add_object(
        &mut doc,
        xdict,
        DynamicBlockData::StretchAction(BlockStretchAction {
            action: action_element("Stretch1", vec![param]),
            points: vec![Vector2::new(0.0, 0.0), Vector2::new(1.0, 1.0)],
            handles: vec![BlockStretchHandle {
                handle: line_handle,
                indexes: vec![1],
            }],
            offsets: BlockActionOffsets {
                distance_multiplier: 1.0,
                ..Default::default()
            },
            ..Default::default()
        }),
    );
    install_graph(&mut doc, xdict, &[param, action]);
    let insert = insert_def(&mut doc);

    let params = vec![(
        "Distance1".to_string(),
        acadrust::objects::BlockEvalValue::Real(6.0),
    )];
    let evaluation = doc.evaluate_dynamic_block(insert, &params).unwrap();
    let line = lines(&evaluation.entities)[0];
    // Only index 1 (end) moves +5, even though it lies outside the frame.
    assert!(near(line.start.x, 10.0));
    assert!(near(line.end.x, 25.0));
}

// ── chaining, cycles, unsupported ────────────────────────────────

#[test]
fn chained_actions_run_in_dependency_order() {
    let (mut doc, def, xdict) = definition_fixture();
    add_line(&mut doc, def, Vector3::ZERO, Vector3::new(1.0, 0.0, 0.0));
    let param = add_point_param(&mut doc, xdict, 1, "Position1", Vector3::ZERO);
    let rotation = add_rotation(&mut doc, xdict, 2, "Angle1");
    let move_handle = add_object(&mut doc, xdict, move_action(vec![param], "Move1"));
    // Rotate depends on the MOVE action: must run after it.
    let rotate_handle = add_object(
        &mut doc,
        xdict,
        DynamicBlockData::RotateAction(base_point_action(
            vec![move_handle, rotation],
            Vector3::ZERO,
            "Rotate1",
        )),
    );
    // Install in reverse order to prove the sort, not list order, decides.
    install_graph(&mut doc, xdict, &[rotate_handle, param, move_handle, rotation]);
    let insert = insert_def(&mut doc);

    let params = vec![
        (
            "Position1".to_string(),
            acadrust::objects::BlockEvalValue::Point([1.0, 0.0]),
        ),
        (
            "Angle1".to_string(),
            acadrust::objects::BlockEvalValue::Real(std::f64::consts::FRAC_PI_2),
        ),
    ];

    let evaluation = doc.evaluate_dynamic_block(insert, &params).unwrap();
    assert_eq!(evaluation.report.executed, vec!["Move1", "Rotate1"]);
    let line = lines(&evaluation.entities)[0];
    // Move +1 in X → (1,0)-(2,0); rotate 90° about origin → (0,1)-(0,2).
    assert!(near(line.start.x, 0.0) && near(line.start.y, 1.0));
    assert!(near(line.end.x, 0.0) && near(line.end.y, 2.0));
}

#[test]
fn cyclic_actions_are_skipped_and_reported() {
    let (mut doc, def, xdict) = definition_fixture();
    add_line(&mut doc, def, Vector3::ZERO, Vector3::new(1.0, 0.0, 0.0));
    let first = add_object(&mut doc, xdict, move_action(Vec::new(), "MoveA"));
    let second = add_object(&mut doc, xdict, move_action(vec![first], "MoveB"));
    if let Some(ObjectType::DynamicBlock(object)) = doc.objects.get_mut(&first) {
        if let DynamicBlockData::MoveAction(action) = &mut object.data {
            action.action.dependencies.push(second);
        }
    }
    install_graph(&mut doc, xdict, &[first, second]);
    let insert = insert_def(&mut doc);

    let evaluation = doc.evaluate_dynamic_block(insert, &[]).unwrap();
    assert!(evaluation.report.executed.is_empty());
    assert_eq!(evaluation.report.cyclic.len(), 2);
    assert!(!evaluation.report.is_faithful());
    let line = lines(&evaluation.entities)[0];
    assert!(near(line.end.x, 1.0) && near(line.end.y, 0.0));
}

#[test]
fn unsupported_action_reports_and_blocks_faithfulness() {
    let (mut doc, def, xdict) = definition_fixture();
    add_line(&mut doc, def, Vector3::ZERO, Vector3::new(1.0, 0.0, 0.0));
    let array = add_object(
        &mut doc,
        xdict,
        DynamicBlockData::ArrayAction(acadrust::objects::BlockArrayAction {
            action: action_element("Array1", Vec::new()),
            column_offset: 2.0,
            row_offset: 0.0,
            ..Default::default()
        }),
    );
    install_graph(&mut doc, xdict, &[array]);
    let insert = insert_def(&mut doc);

    let evaluation = doc.evaluate_dynamic_block(insert, &[]).unwrap();
    assert_eq!(evaluation.report.unsupported, vec!["Array1"]);
    assert!(!evaluation.report.is_faithful());
    // Geometry is preserved, never silently transformed.
    assert_eq!(lines(&evaluation.entities).len(), 1);
}

#[test]
fn non_dynamic_insert_is_error() {
    let mut doc = CadDocument::new();
    let mut record = BlockRecord::new("PLAIN");
    record.handle = doc.allocate_handle();
    doc.block_records.add(record).unwrap();
    let insert = doc
        .add_entity(EntityType::Insert(Insert::new("PLAIN", Vector3::ZERO)))
        .unwrap();
    assert!(doc.evaluate_dynamic_block(insert, &[]).is_err());
}

// ── EXPLODE integration ──────────────────────────────────────────

#[test]
fn explode_integration_evaluates_and_falls_back() {
    let (mut doc, insert, _line_a, _line_b) = visibility_fixture();
    let insert_entity = match doc.get_entity(insert).unwrap() {
        EntityType::Insert(insert) => insert.clone(),
        _ => panic!("expected INSERT"),
    };
    let mut cache = HashMap::new();

    // Off by default: the stored definition geometry keeps both members.
    let plain = insert_entity.explode_from_document_cached(&doc, &mut cache);
    assert_eq!(plain.len(), 2);

    // Opt-in: evaluation filters to the active visibility state.
    doc.dynamic_block_evaluation = true;
    let mut cache = HashMap::new();
    let evaluated = insert_entity.explode_from_document_cached(&doc, &mut cache);
    assert_eq!(evaluated.len(), 1);

    // An unsupported action makes the evaluation non-faithful: explode
    // falls back to the stored geometry instead of substituting.
    let xdict = doc
        .objects
        .iter()
        .find_map(|(handle, object)| match object {
            ObjectType::Dictionary(dictionary)
                if dictionary.owner == doc.block_records.get("DEF").unwrap().handle =>
            {
                Some(*handle)
            }
            _ => None,
        })
        .unwrap();
    let array = add_object(
        &mut doc,
        xdict,
        DynamicBlockData::ArrayAction(acadrust::objects::BlockArrayAction {
            action: action_element("Array1", Vec::new()),
            ..Default::default()
        }),
    );
    let graph_handle = doc
        .objects
        .iter()
        .find_map(|(handle, object)| match object {
            ObjectType::DynamicBlock(dynamic)
                if matches!(dynamic.data, DynamicBlockData::EvaluationGraph(_)) =>
            {
                Some(*handle)
            }
            _ => None,
        })
        .unwrap();
    if let Some(ObjectType::DynamicBlock(object)) = doc.objects.get_mut(&graph_handle) {
        if let DynamicBlockData::EvaluationGraph(graph) = &mut object.data {
            graph.nodes.push(BlockEvaluationNode {
                id: graph.nodes.len() as i32,
                expression: array,
                ..Default::default()
            });
        }
    }
    let mut cache = HashMap::new();
    let fallback = insert_entity.explode_from_document_cached(&doc, &mut cache);
    assert_eq!(fallback.len(), 2);
    let _ = DynamicEvalReport::default();
}

#[test]
fn explode_cache_separates_inserts_with_different_saved_states() {
    // Major-4 regression: two INSERTs share block name and transform but
    // hold different saved visibility states; one shared explode cache must
    // not serve the first INSERT's geometry to the second.
    let (mut doc, insert_a, line_a, line_b) = visibility_fixture();
    let insert_b = insert_def(&mut doc);
    attach_saved_visibility(&mut doc, insert_b, 1, "B");
    doc.dynamic_block_evaluation = true;

    let entity_a = match doc.get_entity(insert_a).unwrap() {
        EntityType::Insert(insert) => insert.clone(),
        _ => panic!("expected INSERT"),
    };
    let entity_b = match doc.get_entity(insert_b).unwrap() {
        EntityType::Insert(insert) => insert.clone(),
        _ => panic!("expected INSERT"),
    };
    assert_eq!(entity_a.block_name, entity_b.block_name);
    assert_eq!(entity_a.insert_point, entity_b.insert_point);

    let mut cache = HashMap::new();
    let first = entity_a.explode_from_document_cached(&doc, &mut cache);
    let second = entity_b.explode_from_document_cached(&doc, &mut cache);
    let handles = |pieces: &[std::sync::Arc<EntityType>]| -> Vec<Handle> {
        pieces.iter().map(|piece| piece.common().handle).collect()
    };
    assert_eq!(handles(&first), vec![line_a]);
    assert_eq!(handles(&second), vec![line_b]);
}

// ── v2: action selection sets ────────────────────────────────

fn add_circle(doc: &mut CadDocument, def: Handle, center: Vector3, radius: f64) -> Handle {
    let mut circle = Circle::new();
    circle.center = center;
    circle.radius = radius;
    circle.common.owner_handle = def;
    doc.add_entity(EntityType::Circle(circle)).unwrap()
}

fn circles(evaluation: &[EntityType]) -> Vec<&Circle> {
    evaluation
        .iter()
        .filter_map(|entity| match entity {
            EntityType::Circle(circle) => Some(circle),
            _ => None,
        })
        .collect()
}

/// Circle + two lines; the move action records only the two lines in its
/// dependencies — the layout AutoCAD writes in point.dwg.
fn move_selection_fixture() -> (CadDocument, Handle) {
    let (mut doc, def, xdict) = definition_fixture();
    add_circle(&mut doc, def, Vector3::ZERO, 1.0);
    let line_a = add_line(&mut doc, def, Vector3::ZERO, Vector3::new(1.0, 0.0, 0.0));
    let line_b = add_line(
        &mut doc,
        def,
        Vector3::new(0.0, 1.0, 0.0),
        Vector3::new(1.0, 1.0, 0.0),
    );
    let param = add_point_param(&mut doc, xdict, 1, "Position1", Vector3::ZERO);
    let action = add_object(
        &mut doc,
        xdict,
        move_action(vec![param, line_a, line_b], "Move1"),
    );
    install_graph(&mut doc, xdict, &[param, action]);
    let insert = insert_def(&mut doc);
    (doc, insert)
}

#[test]
fn move_action_selection_scopes_to_recorded_entities() {
    let (doc, insert) = move_selection_fixture();
    let params = vec![(
        "Position1".to_string(),
        acadrust::objects::BlockEvalValue::Point([5.0, 0.0]),
    )];
    let evaluation = doc.evaluate_dynamic_block(insert, &params).unwrap();
    // The unselected circle stays at its definition position.
    let circle = circles(&evaluation.entities)[0];
    assert!(near(circle.center.x, 0.0) && near(circle.center.y, 0.0));
    assert!(near(circle.radius, 1.0));
    // Both selected lines translate by the full delta.
    let moved = lines(&evaluation.entities);
    assert_eq!(moved.len(), 2);
    for line in moved {
        assert!(near(line.start.x, 5.0) && near(line.end.x, 6.0));
    }
    assert_eq!(evaluation.report.executed, vec!["Move1"]);
    assert_eq!(evaluation.report.whole_block_actions, 0);
    assert!(evaluation.report.is_faithful());
}

#[test]
fn rotate_action_selection_scopes_to_recorded_entities() {
    let (mut doc, def, xdict) = definition_fixture();
    add_circle(&mut doc, def, Vector3::new(3.0, 0.0, 0.0), 1.0);
    let line = add_line(
        &mut doc,
        def,
        Vector3::new(1.0, 0.0, 0.0),
        Vector3::new(2.0, 0.0, 0.0),
    );
    let param = add_rotation(&mut doc, xdict, 1, "Angle1");
    let action = add_object(
        &mut doc,
        xdict,
        DynamicBlockData::RotateAction(base_point_action(
            vec![param, line],
            Vector3::ZERO,
            "Rotate1",
        )),
    );
    install_graph(&mut doc, xdict, &[param, action]);
    let insert = insert_def(&mut doc);

    let params = vec![(
        "Angle1".to_string(),
        acadrust::objects::BlockEvalValue::Real(std::f64::consts::FRAC_PI_2),
    )];
    let evaluation = doc.evaluate_dynamic_block(insert, &params).unwrap();
    let circle = circles(&evaluation.entities)[0];
    assert!(near(circle.center.x, 3.0) && near(circle.center.y, 0.0));
    let rotated = lines(&evaluation.entities)[0];
    assert!(near(rotated.start.x, 0.0) && near(rotated.start.y, 1.0));
    assert!(near(rotated.end.x, 0.0) && near(rotated.end.y, 2.0));
    assert_eq!(evaluation.report.whole_block_actions, 0);
}

#[test]
fn scale_action_selection_scopes_to_recorded_entities() {
    let (mut doc, def, xdict) = definition_fixture();
    add_circle(&mut doc, def, Vector3::new(3.0, 0.0, 0.0), 1.0);
    let line = add_line(
        &mut doc,
        def,
        Vector3::new(1.0, 0.0, 0.0),
        Vector3::new(2.0, 0.0, 0.0),
    );
    let param = add_linear(
        &mut doc,
        xdict,
        1,
        "Distance1",
        Vector3::ZERO,
        Vector3::new(1.0, 0.0, 0.0),
    );
    let action = add_object(
        &mut doc,
        xdict,
        DynamicBlockData::ScaleAction(base_point_action(vec![param, line], Vector3::ZERO, "Scale1")),
    );
    install_graph(&mut doc, xdict, &[param, action]);
    let insert = insert_def(&mut doc);

    let params = vec![(
        "Distance1".to_string(),
        acadrust::objects::BlockEvalValue::Real(2.0),
    )];
    let evaluation = doc.evaluate_dynamic_block(insert, &params).unwrap();
    let circle = circles(&evaluation.entities)[0];
    assert!(near(circle.center.x, 3.0) && near(circle.radius, 1.0));
    let scaled = lines(&evaluation.entities)[0];
    assert!(near(scaled.start.x, 2.0) && near(scaled.end.x, 4.0));
    assert_eq!(evaluation.report.whole_block_actions, 0);
}

#[test]
fn flip_action_selection_scopes_to_recorded_entities() {
    let (mut doc, def, xdict) = definition_fixture();
    add_circle(&mut doc, def, Vector3::new(3.0, 2.0, 0.0), 1.0);
    let line = add_line(
        &mut doc,
        def,
        Vector3::new(1.0, 2.0, 0.0),
        Vector3::new(3.0, 2.0, 0.0),
    );
    // Flip line = X axis (base (0,0) → end (1,0)).
    let param = add_flip(&mut doc, xdict, 1, "Flip1");
    let action = add_object(
        &mut doc,
        xdict,
        DynamicBlockData::FlipAction(BlockFlipAction {
            action: action_element("Flip1Action", vec![param, line]),
            ..Default::default()
        }),
    );
    install_graph(&mut doc, xdict, &[param, action]);
    let insert = insert_def(&mut doc);

    let params = vec![(
        "Flip1".to_string(),
        acadrust::objects::BlockEvalValue::Short(1),
    )];
    let evaluation = doc.evaluate_dynamic_block(insert, &params).unwrap();
    let circle = circles(&evaluation.entities)[0];
    assert!(near(circle.center.x, 3.0) && near(circle.center.y, 2.0));
    let flipped = lines(&evaluation.entities)[0];
    assert!(near(flipped.start.y, -2.0) && near(flipped.end.y, -2.0));
    assert_eq!(evaluation.report.whole_block_actions, 0);
}

#[test]
fn selection_hidden_by_visibility_does_not_widen_to_whole_block() {
    let (mut doc, def, xdict) = definition_fixture();
    let line_a = add_line(&mut doc, def, Vector3::ZERO, Vector3::new(1.0, 0.0, 0.0));
    let line_b = add_line(&mut doc, def, Vector3::ZERO, Vector3::new(0.0, 1.0, 0.0));
    let visibility = add_visibility(
        &mut doc,
        xdict,
        1,
        "Visibility1",
        vec![line_a, line_b],
        vec![("A", vec![line_a]), ("B", vec![line_b])],
    );
    let param = add_point_param(&mut doc, xdict, 2, "Position1", Vector3::ZERO);
    // The move selects only line_b, which the default state A hides.
    let action = add_object(&mut doc, xdict, move_action(vec![param, line_b], "Move1"));
    install_graph(&mut doc, xdict, &[visibility, param, action]);
    let insert = insert_def(&mut doc);

    let params = vec![(
        "Position1".to_string(),
        acadrust::objects::BlockEvalValue::Point([5.0, 0.0]),
    )];
    let evaluation = doc.evaluate_dynamic_block(insert, &params).unwrap();
    assert_eq!(evaluation.entities.len(), 1);
    let survivor = lines(&evaluation.entities)[0];
    assert!(near(survivor.start.x, 0.0) && near(survivor.end.x, 1.0));
    assert_eq!(evaluation.report.whole_block_actions, 0);
}

// ── v2: real AutoCAD fixture (point.dwg) ──────────────────────

fn point_dwg_document() -> CadDocument {
    DwgReader::from_file("tests/fixtures/dynamic-blocks/point.dwg")
        .unwrap()
        .read()
        .unwrap()
}

/// In point.dwg the Move action selects the two lines but not the circle;
/// a +5 X override must leave the circle at its definition position.
fn assert_point_dwg_move_selection(doc: &CadDocument) {
    let insert = doc
        .entities_in_block("*Model_Space")
        .filter_map(|entity| match entity {
            EntityType::Insert(insert) => Some(insert.common.handle),
            _ => None,
        })
        .find(|handle| doc.evaluate_dynamic_block(*handle, &[]).is_ok())
        .expect("model space carries a dynamic INSERT");
    let params = vec![(
        "dynamic_pos".to_string(),
        acadrust::objects::BlockEvalValue::Point([5.0, 0.0]),
    )];
    let evaluation = doc.evaluate_dynamic_block(insert, &params).unwrap();
    assert_eq!(evaluation.entities.len(), 3);
    assert_eq!(evaluation.report.whole_block_actions, 0);
    assert!(evaluation.report.is_faithful());
    for entity in &evaluation.entities {
        let original = doc.get_entity(entity.common().handle).unwrap();
        match (entity, original) {
            (EntityType::Circle(evaluated), EntityType::Circle(stored)) => {
                assert!(near(evaluated.center.x, stored.center.x));
                assert!(near(evaluated.center.y, stored.center.y));
                assert!(near(evaluated.radius, stored.radius));
            }
            (EntityType::Line(evaluated), EntityType::Line(stored)) => {
                assert!(near(evaluated.start.x, stored.start.x + 5.0));
                assert!(near(evaluated.start.y, stored.start.y));
                assert!(near(evaluated.end.x, stored.end.x + 5.0));
                assert!(near(evaluated.end.y, stored.end.y));
            }
            other => panic!("unexpected entity pair: {other:?}"),
        }
    }
}

#[test]
fn real_point_dwg_move_selection_leaves_unselected_circle() {
    assert_point_dwg_move_selection(&point_dwg_document());
}

#[test]
fn real_point_dwg_move_selection_survives_dxf_roundtrip() {
    let doc = point_dwg_document();
    let dxf = DxfWriter::new(&doc).write_to_vec().unwrap();
    let roundtripped = DxfReader::from_reader(Cursor::new(dxf))
        .unwrap()
        .read()
        .unwrap();
    assert_point_dwg_move_selection(&roundtripped);
}

// ── v3: array action ──────────────────────────────────────

fn add_xy(
    doc: &mut CadDocument,
    xdict: Handle,
    node_id: i32,
    x_label: &str,
    y_label: &str,
    base: Vector3,
    end: Vector3,
) -> Handle {
    let value = BlockXYParameter {
        parameter: two_point(base, end, node_id, "XY1"),
        x_label: x_label.into(),
        y_label: y_label.into(),
        ..Default::default()
    };
    add_object(doc, xdict, DynamicBlockData::XYParameter(value))
}

fn array_action(deps: Vec<Handle>, col_off: f64, row_off: f64, name: &str) -> DynamicBlockData {
    DynamicBlockData::ArrayAction(BlockArrayAction {
        action: action_element(name, deps),
        column_offset: col_off,
        row_offset: row_off,
        ..Default::default()
    })
}

fn sorted_unique(values: &mut Vec<f64>) {
    values.sort_by(|a, b| a.partial_cmp(b).unwrap());
    values.dedup_by(|a, b| near(*a, *b));
}

#[test]
fn xy_array_replicates_selection_into_grid() {
    let (mut doc, def, xdict) = definition_fixture();
    let selected = add_circle(&mut doc, def, Vector3::ZERO, 1.0);
    add_circle(&mut doc, def, Vector3::new(100.0, 100.0, 0.0), 1.0);
    let param = add_xy(
        &mut doc,
        xdict,
        1,
        "X1",
        "Y1",
        Vector3::ZERO,
        Vector3::new(1.0, 1.0, 0.0),
    );
    let action = add_object(
        &mut doc,
        xdict,
        array_action(vec![param, selected], 25.0, 20.0, "Array1"),
    );
    install_graph(&mut doc, xdict, &[param, action]);
    let insert = insert_def(&mut doc);

    let params = vec![
        ("X1".to_string(), acadrust::objects::BlockEvalValue::Real(75.0)),
        ("Y1".to_string(), acadrust::objects::BlockEvalValue::Real(80.0)),
    ];
    let evaluation = doc.evaluate_dynamic_block(insert, &params).unwrap();
    let cs = circles(&evaluation.entities);
    // floor(75/25)=3 columns × floor(80/20)=4 rows = 12 copies, plus the
    // unselected circle.
    assert_eq!(cs.len(), 13);
    let mut grid: Vec<(f64, f64)> = cs
        .iter()
        .filter(|c| !(near(c.center.x, 100.0) && near(c.center.y, 100.0)))
        .map(|c| (c.center.x, c.center.y))
        .collect();
    grid.sort_by(|a, b| a.partial_cmp(b).unwrap());
    let mut expected: Vec<(f64, f64)> = Vec::new();
    for row in 0..4 {
        for col in 0..3 {
            expected.push((col as f64 * 25.0, row as f64 * 20.0));
        }
    }
    expected.sort_by(|a, b| a.partial_cmp(b).unwrap());
    assert_eq!(grid.len(), expected.len());
    for (g, e) in grid.iter().zip(&expected) {
        assert!(near(g.0, e.0) && near(g.1, e.1));
    }
    assert!(cs
        .iter()
        .any(|c| near(c.center.x, 100.0) && near(c.center.y, 100.0) && near(c.radius, 1.0)));
    assert_eq!(evaluation.report.executed, vec!["Array1"]);
    assert_eq!(evaluation.report.whole_block_actions, 0);
    assert!(evaluation.report.is_faithful());
}

#[test]
fn linear_array_replicates_along_parameter_direction() {
    let (mut doc, def, xdict) = definition_fixture();
    let selected = add_circle(&mut doc, def, Vector3::ZERO, 1.0);
    let param = add_linear(
        &mut doc,
        xdict,
        1,
        "Distance1",
        Vector3::ZERO,
        Vector3::new(1.0, 0.0, 0.0),
    );
    let action = add_object(
        &mut doc,
        xdict,
        array_action(vec![param, selected], 10.0, 20.0, "Array1"),
    );
    install_graph(&mut doc, xdict, &[param, action]);
    let insert = insert_def(&mut doc);

    let params = vec![(
        "Distance1".to_string(),
        acadrust::objects::BlockEvalValue::Real(35.0),
    )];
    let evaluation = doc.evaluate_dynamic_block(insert, &params).unwrap();
    let cs = circles(&evaluation.entities);
    assert_eq!(cs.len(), 3); // floor(35/10)
    let mut xs: Vec<f64> = cs.iter().map(|c| c.center.x).collect();
    sorted_unique(&mut xs);
    assert_eq!(xs.len(), 3);
    assert!(near(xs[0], 0.0) && near(xs[1], 10.0) && near(xs[2], 20.0));
    for c in &cs {
        assert!(near(c.center.y, 0.0));
    }
    assert!(evaluation.report.is_faithful());
}

#[test]
fn array_with_zero_spacing_is_reported_unsupported() {
    let (mut doc, def, xdict) = definition_fixture();
    let selected = add_circle(&mut doc, def, Vector3::ZERO, 1.0);
    let param = add_xy(
        &mut doc,
        xdict,
        1,
        "X1",
        "Y1",
        Vector3::ZERO,
        Vector3::new(1.0, 1.0, 0.0),
    );
    let action = add_object(
        &mut doc,
        xdict,
        array_action(vec![param, selected], 0.0, 20.0, "Array1"),
    );
    install_graph(&mut doc, xdict, &[param, action]);
    let insert = insert_def(&mut doc);

    let params = vec![
        ("X1".to_string(), acadrust::objects::BlockEvalValue::Real(75.0)),
        ("Y1".to_string(), acadrust::objects::BlockEvalValue::Real(80.0)),
    ];
    let evaluation = doc.evaluate_dynamic_block(insert, &params).unwrap();
    assert_eq!(circles(&evaluation.entities).len(), 1);
    assert_eq!(evaluation.report.unsupported, vec!["Array1"]);
    assert!(!evaluation.report.is_faithful());
}

// ── v3: real AutoCAD fixture (xy.dwg) ──────────────────────

fn xy_dwg_document() -> CadDocument {
    DwgReader::from_file("tests/fixtures/dynamic-blocks/xy.dwg")
        .unwrap()
        .read()
        .unwrap()
}

/// xy.dwg bakes a 4-column × 5-row circle array (column spacing 25, row
/// spacing 20). Evaluating the saved state must reproduce the count, the
/// column positions and the row spacing exactly. AutoCAD additionally insets
/// the row phase by half the circle extent; v3 reproduces the grid geometry
/// up to that constant offset (a documented boundary).
fn assert_xy_dwg_array(doc: &CadDocument) {
    let evaluation = doc
        .entities_in_block("*Model_Space")
        .filter_map(|entity| match entity {
            EntityType::Insert(insert) => Some(insert.common.handle),
            _ => None,
        })
        .filter_map(|handle| doc.evaluate_dynamic_block(handle, &[]).ok())
        .find(|eval| circles(&eval.entities).len() == 20)
        .expect("xy.dwg carries a 20-circle array INSERT");
    assert!(evaluation.report.is_faithful());
    assert_eq!(evaluation.report.whole_block_actions, 0);
    let cs = circles(&evaluation.entities);
    assert_eq!(cs.len(), 20);
    for c in &cs {
        assert!(near(c.radius, 5.0));
    }
    let mut xs: Vec<f64> = cs.iter().map(|c| c.center.x).collect();
    sorted_unique(&mut xs);
    assert_eq!(xs.len(), 4);
    for (x, expected) in xs.iter().zip([0.0, 25.0, 50.0, 75.0]) {
        assert!(near(*x, expected));
    }
    let mut ys: Vec<f64> = cs.iter().map(|c| c.center.y).collect();
    sorted_unique(&mut ys);
    assert_eq!(ys.len(), 5);
    for pair in ys.windows(2) {
        assert!(near(pair[1] - pair[0], 20.0));
    }
}

#[test]
fn real_xy_dwg_array_reproduces_count_spacing_and_columns() {
    assert_xy_dwg_array(&xy_dwg_document());
}

#[test]
fn real_xy_dwg_array_survives_dxf_roundtrip() {
    let doc = xy_dwg_document();
    let dxf = DxfWriter::new(&doc).write_to_vec().unwrap();
    let roundtripped = DxfReader::from_reader(Cursor::new(dxf))
        .unwrap()
        .read()
        .unwrap();
    assert_xy_dwg_array(&roundtripped);
}

// ── v4: Lookup table-driven parameter propagation ──────────────

fn add_lookup_param(
    doc: &mut CadDocument,
    xdict: Handle,
    node_id: i32,
    action_node_id: i32,
    name: &str,
) -> Handle {
    let value = BlockLookupParameter {
        parameter: one_point(Vector3::ZERO, node_id, name),
        index: action_node_id,
        lookup_name: name.into(),
        lookup_description: String::new(),
    };
    add_object(doc, xdict, DynamicBlockData::LookupParameter(value))
}

fn lookup_column(
    node_id: i32,
    lookup_property: bool,
    connection: &str,
    unmatched: &str,
) -> BlockLookupColumn {
    BlockLookupColumn {
        node_id,
        value_type: if lookup_property { 1 } else { 40 },
        property_type: if lookup_property { 0 } else { 2 },
        lookup_property,
        unmatched_name: unmatched.into(),
        writable: lookup_property,
        connection_name: connection.into(),
    }
}

fn lookup_action(
    node_id: i32,
    deps: Vec<Handle>,
    columns: Vec<BlockLookupColumn>,
    expressions: &[&str],
    name: &str,
) -> DynamicBlockData {
    let column_count = columns.len() as i32;
    let row_count = (expressions.len() / columns.len().max(1)) as i32;
    let mut action = action_element(name, deps);
    action.element.eval.node_id = node_id;
    DynamicBlockData::LookupAction(BlockLookupAction {
        action,
        row_count,
        column_count,
        expressions: expressions.iter().map(|text| text.to_string()).collect(),
        columns,
        flag_280: false,
    })
}

/// A two-column choice list (numeric output + label) driving one parameter.
fn lookup_move_fixture() -> (CadDocument, Handle) {
    let (mut doc, def, xdict) = definition_fixture();
    let circle = add_circle(&mut doc, def, Vector3::ZERO, 1.0);
    let linear = add_linear(
        &mut doc,
        xdict,
        10,
        "Distance1",
        Vector3::ZERO,
        Vector3::new(5.0, 0.0, 0.0),
    );
    let lookup_param = add_lookup_param(&mut doc, xdict, 20, 30, "Lookup1");
    let columns = vec![
        lookup_column(10, false, "UpdatedDistance", "Custom"),
        lookup_column(20, true, "lookupString", "Custom"),
    ];
    let lookup = add_object(
        &mut doc,
        xdict,
        lookup_action(30, vec![], columns, &["5", "Small", "12", "Large"], "Lookup1"),
    );
    let move_handle = add_object(&mut doc, xdict, move_action(vec![circle, linear], "Move1"));
    install_graph(&mut doc, xdict, &[linear, lookup_param, lookup, move_handle]);
    let insert = insert_def(&mut doc);
    (doc, insert)
}

#[test]
fn lookup_choice_list_drives_linear_move() {
    let (doc, insert) = lookup_move_fixture();
    let large = doc
        .evaluate_dynamic_block(
            insert,
            &[("Lookup1".into(), BlockEvalValue::Text("Large".into()))],
        )
        .unwrap();
    assert!(large.report.is_faithful());
    assert_eq!(large.report.whole_block_actions, 0);
    assert!(large.report.executed.iter().any(|name| name == "Lookup1"));
    assert!(large.report.executed.iter().any(|name| name == "Move1"));
    let cs = circles(&large.entities);
    assert_eq!(cs.len(), 1);
    // Large row sets Distance1 = 12; definition default 5 → delta (7, 0).
    assert!(near(cs[0].center.x, 7.0));
    assert!(near(cs[0].center.y, 0.0));

    let small = doc
        .evaluate_dynamic_block(
            insert,
            &[("Lookup1".into(), BlockEvalValue::Text("Small".into()))],
        )
        .unwrap();
    assert!(small.report.is_faithful());
    assert!(near(circles(&small.entities)[0].center.x, 0.0));

    // No override and no saved cache: the unmatched fallback keeps defaults.
    let default = doc.evaluate_dynamic_block(insert, &[]).unwrap();
    assert!(default.report.is_faithful());
    assert!(default.report.executed.iter().any(|name| name == "Lookup1"));
    assert!(near(circles(&default.entities)[0].center.x, 0.0));
}

#[test]
fn lookup_choice_list_drives_rotation() {
    let (mut doc, def, xdict) = definition_fixture();
    let line = add_line(&mut doc, def, Vector3::ZERO, Vector3::new(1.0, 0.0, 0.0));
    let rotation = add_rotation(&mut doc, xdict, 10, "Angle1");
    let lookup_param = add_lookup_param(&mut doc, xdict, 20, 30, "Lookup1");
    let columns = vec![
        lookup_column(10, false, "UpdatedAngle", "Custom"),
        lookup_column(20, true, "lookupString", "Custom"),
    ];
    let quarter = std::f64::consts::FRAC_PI_2.to_string();
    let lookup = add_object(
        &mut doc,
        xdict,
        lookup_action(
            30,
            vec![],
            columns,
            &["0", "Zero", quarter.as_str(), "Quarter"],
            "Lookup1",
        ),
    );
    let rotate = add_object(
        &mut doc,
        xdict,
        DynamicBlockData::RotateAction(base_point_action(
            vec![line, rotation],
            Vector3::ZERO,
            "Rotate1",
        )),
    );
    install_graph(&mut doc, xdict, &[rotation, lookup_param, lookup, rotate]);
    let insert = insert_def(&mut doc);
    let eval = doc
        .evaluate_dynamic_block(
            insert,
            &[("Lookup1".into(), BlockEvalValue::Text("Quarter".into()))],
        )
        .unwrap();
    assert!(eval.report.is_faithful());
    let ls = lines(&eval.entities);
    assert_eq!(ls.len(), 1);
    assert!(near(ls[0].end.x, 0.0));
    assert!(near(ls[0].end.y, 1.0));
}

#[test]
fn lookup_malformed_table_is_unsupported() {
    let (mut doc, def, xdict) = definition_fixture();
    let circle = add_circle(&mut doc, def, Vector3::ZERO, 1.0);
    let linear = add_linear(
        &mut doc,
        xdict,
        10,
        "Distance1",
        Vector3::ZERO,
        Vector3::new(5.0, 0.0, 0.0),
    );
    let lookup_param = add_lookup_param(&mut doc, xdict, 20, 30, "Lookup1");
    let columns = vec![
        lookup_column(10, false, "UpdatedDistance", "Custom"),
        lookup_column(20, true, "lookupString", "Custom"),
    ];
    // Three cells for a two-column table: dimensions do not line up.
    let lookup = add_object(
        &mut doc,
        xdict,
        lookup_action(30, vec![], columns, &["5", "Small", "12"], "Lookup1"),
    );
    let move_handle = add_object(&mut doc, xdict, move_action(vec![circle, linear], "Move1"));
    install_graph(&mut doc, xdict, &[linear, lookup_param, lookup, move_handle]);
    let insert = insert_def(&mut doc);
    let eval = doc
        .evaluate_dynamic_block(
            insert,
            &[("Lookup1".into(), BlockEvalValue::Text("Large".into()))],
        )
        .unwrap();
    assert!(!eval.report.is_faithful());
    assert!(eval.report.unsupported.iter().any(|name| name == "Lookup1"));
    assert!(near(circles(&eval.entities)[0].center.x, 0.0));
}

#[test]
fn lookup_non_numeric_output_is_unsupported() {
    let (mut doc, def, xdict) = definition_fixture();
    let circle = add_circle(&mut doc, def, Vector3::ZERO, 1.0);
    let linear = add_linear(
        &mut doc,
        xdict,
        10,
        "Distance1",
        Vector3::ZERO,
        Vector3::new(5.0, 0.0, 0.0),
    );
    let lookup_param = add_lookup_param(&mut doc, xdict, 20, 30, "Lookup1");
    let columns = vec![
        lookup_column(10, false, "UpdatedDistance", "Custom"),
        lookup_column(20, true, "lookupString", "Custom"),
    ];
    let lookup = add_object(
        &mut doc,
        xdict,
        lookup_action(30, vec![], columns, &["abc", "Small"], "Lookup1"),
    );
    let move_handle = add_object(&mut doc, xdict, move_action(vec![circle, linear], "Move1"));
    install_graph(&mut doc, xdict, &[linear, lookup_param, lookup, move_handle]);
    let insert = insert_def(&mut doc);
    let eval = doc
        .evaluate_dynamic_block(
            insert,
            &[("Lookup1".into(), BlockEvalValue::Text("Small".into()))],
        )
        .unwrap();
    assert!(!eval.report.is_faithful());
    assert!(eval.report.unsupported.iter().any(|name| name == "Lookup1"));
    assert!(near(circles(&eval.entities)[0].center.x, 0.0));
}

// ── v4: real AutoCAD fixture (lookup.dwg) ──────────────────

fn lookup_dwg_document() -> CadDocument {
    DwgReader::from_file("tests/fixtures/dynamic-blocks/lookup.dwg")
        .unwrap()
        .read()
        .unwrap()
}

/// The block draws a two-line centre cross; its centre is the mean of the
/// four endpoints. Returns None when the evaluation is not a cross.
fn cross_center(evaluation: &[EntityType]) -> Option<Vector3> {
    let ls = lines(evaluation);
    if ls.len() != 2 {
        return None;
    }
    let mut sum = Vector3::ZERO;
    for line in &ls {
        sum = sum + line.start + line.end;
    }
    Some(sum * 0.25)
}

/// lookup.dwg bakes a reverse lookup table (Size 5/6/8 → distance 5/6/8 and
/// point 2.5/3/4). The saved INSERT is a custom unmatched state (distance 8);
/// selecting a label propagates the row into the Linear/Point parameters. The
/// cross centre lands at point + (distance - default_distance, 0), so Size 5
/// gives (2.5, 2.5), Size 6 (4, 3) and Size 8 (7, 4).
fn assert_lookup_dwg_propagation(doc: &CadDocument) {
    let insert = doc
        .entities_in_block("*Model_Space")
        .filter_map(|entity| match entity {
            EntityType::Insert(insert) => Some(insert.common.handle),
            _ => None,
        })
        .find(|&handle| {
            doc.evaluate_dynamic_block(handle, &[])
                .ok()
                .and_then(|eval| cross_center(&eval.entities))
                .map(|center| near(center.x, 3.5353643034168591))
                .unwrap_or(false)
        })
        .expect("lookup.dwg carries the distance-8 custom INSERT");
    let saved = doc.evaluate_dynamic_block(insert, &[]).unwrap();
    assert!(saved.report.is_faithful());
    assert!(saved.report.executed.iter().any(|name| name == "Lookup1"));
    let center = cross_center(&saved.entities).unwrap();
    assert!(near(center.x, 3.5353643034168591));
    assert!(near(center.y, -0.6616789453847973));
    for (label, x, y) in [
        ("Size 5", 2.5, 2.5),
        ("Size 6 ", 4.0, 3.0),
        ("Size 8", 7.0, 4.0),
    ] {
        let eval = doc
            .evaluate_dynamic_block(
                insert,
                &[("Lookup Label Name".into(), BlockEvalValue::Text(label.into()))],
            )
            .unwrap();
        assert!(eval.report.is_faithful(), "label {label:?}");
        assert!(eval.report.executed.iter().any(|name| name == "Lookup1"));
        let center = cross_center(&eval.entities).unwrap();
        assert!(near(center.x, x), "label {label:?} x");
        assert!(near(center.y, y), "label {label:?} y");
    }
}

#[test]
fn real_lookup_dwg_propagates_selected_row() {
    assert_lookup_dwg_propagation(&lookup_dwg_document());
}

#[test]
fn real_lookup_dwg_propagation_survives_dxf_roundtrip() {
    let doc = lookup_dwg_document();
    let dxf = DxfWriter::new(&doc).write_to_vec().unwrap();
    let roundtripped = DxfReader::from_reader(Cursor::new(dxf))
        .unwrap()
        .read()
        .unwrap();
    assert_lookup_dwg_propagation(&roundtripped);
}

// ── v5: PolarStretch distance-driven subset ──────────────────

fn add_polar(
    doc: &mut CadDocument,
    xdict: Handle,
    node_id: i32,
    base: Vector3,
    end: Vector3,
    dist_name: &str,
    angle_name: &str,
) -> Handle {
    let value = BlockPolarParameter {
        parameter: two_point(base, end, node_id, "Polar1"),
        distance_name: dist_name.into(),
        angle_name: angle_name.into(),
        ..Default::default()
    };
    add_object(doc, xdict, DynamicBlockData::PolarParameter(value))
}

fn polar_stretch_action(
    deps: Vec<Handle>,
    points: Vec<Vector2>,
    bindings: Vec<BlockStretchHandle>,
    handles: Vec<Handle>,
    multiplier: f64,
    name: &str,
) -> DynamicBlockData {
    DynamicBlockData::PolarStretchAction(BlockPolarStretchAction {
        action: action_element(name, deps),
        points,
        bindings,
        handles,
        distance_multiplier: multiplier,
        ..Default::default()
    })
}

/// A polar parameter (base origin, end (5,0)) drives a polar stretch whose
/// binding moves the line's end vertex and whose rigid-move handle carries a
/// circle; both lie inside the stretch frame x[4,6] y[-1,1].
fn polar_stretch_fixture(multiplier: f64) -> (CadDocument, Handle) {
    let (mut doc, def, xdict) = definition_fixture();
    let line = add_line(&mut doc, def, Vector3::ZERO, Vector3::new(5.0, 0.0, 0.0));
    let circle = add_circle(&mut doc, def, Vector3::new(5.0, 0.5, 0.0), 0.25);
    let polar = add_polar(
        &mut doc,
        xdict,
        10,
        Vector3::ZERO,
        Vector3::new(5.0, 0.0, 0.0),
        "Distance1",
        "Angle1",
    );
    let stretch = add_object(
        &mut doc,
        xdict,
        polar_stretch_action(
            vec![polar, line, circle],
            vec![Vector2::new(4.0, -1.0), Vector2::new(6.0, 1.0)],
            vec![BlockStretchHandle {
                handle: line,
                indexes: vec![1],
            }],
            vec![circle],
            multiplier,
            "PolarStretch1",
        ),
    );
    install_graph(&mut doc, xdict, &[polar, stretch]);
    let insert = insert_def(&mut doc);
    (doc, insert)
}

#[test]
fn polar_stretch_distance_drives_binding_and_rigid() {
    let (doc, insert) = polar_stretch_fixture(1.0);
    // Distance 5 → 8 at unchanged angle 0: delta (3, 0).
    let eval = doc
        .evaluate_dynamic_block(insert, &[("Distance1".into(), BlockEvalValue::Real(8.0))])
        .unwrap();
    assert!(eval.report.is_faithful());
    assert_eq!(eval.report.whole_block_actions, 0);
    assert!(eval.report.executed.iter().any(|name| name == "PolarStretch1"));
    let ls = lines(&eval.entities);
    assert_eq!(ls.len(), 1);
    assert!(near(ls[0].start.x, 0.0));
    assert!(near(ls[0].start.y, 0.0));
    assert!(near(ls[0].end.x, 8.0));
    assert!(near(ls[0].end.y, 0.0));
    let cs = circles(&eval.entities);
    assert_eq!(cs.len(), 1);
    assert!(near(cs[0].center.x, 8.0));
    assert!(near(cs[0].center.y, 0.5));
}

#[test]
fn polar_stretch_angle_change_is_unsupported() {
    let (doc, insert) = polar_stretch_fixture(1.0);
    // An angle change engages the unmodeled rotation component: report
    // unsupported and keep the stored geometry rather than mis-drawing.
    let eval = doc
        .evaluate_dynamic_block(
            insert,
            &[
                ("Angle1".into(), BlockEvalValue::Real(0.5)),
                ("Distance1".into(), BlockEvalValue::Real(8.0)),
            ],
        )
        .unwrap();
    assert!(!eval.report.is_faithful());
    assert!(eval.report.unsupported.iter().any(|name| name == "PolarStretch1"));
    let ls = lines(&eval.entities);
    assert!(near(ls[0].end.x, 5.0));
    let cs = circles(&eval.entities);
    assert!(near(cs[0].center.x, 5.0));
}

#[test]
fn polar_stretch_multiplier_scales_delta() {
    let (doc, insert) = polar_stretch_fixture(2.0);
    // (8 - 5) * multiplier 2 = 6 → end and circle land at x = 11.
    let eval = doc
        .evaluate_dynamic_block(insert, &[("Distance1".into(), BlockEvalValue::Real(8.0))])
        .unwrap();
    assert!(eval.report.is_faithful());
    let ls = lines(&eval.entities);
    assert!(near(ls[0].end.x, 11.0));
    let cs = circles(&eval.entities);
    assert!(near(cs[0].center.x, 11.0));
}

// ── v5: real AutoCAD fixture (polar.dwg) ──────────────────

fn polar_dwg_document() -> CadDocument {
    DwgReader::from_file("tests/fixtures/dynamic-blocks/polar.dwg")
        .unwrap()
        .read()
        .unwrap()
}

/// polar.dwg carries two INSERTs: a default-state one (saved distance/angle
/// equal the definition, so both polar stretches evaluate at zero delta and
/// the geometry matches the baked *U6 representation) and an angle-changed
/// one whose rotation component is unsupported (stored geometry kept).
fn assert_polar_dwg(doc: &CadDocument) {
    let mut default_found = false;
    let mut rotated_found = false;
    for entity in doc.entities_in_block("*Model_Space") {
        let EntityType::Insert(insert) = entity else {
            continue;
        };
        let eval = doc.evaluate_dynamic_block(insert.common.handle, &[]).unwrap();
        if eval.report.is_faithful()
            && eval.report.executed.iter().any(|name| name == "Polar Stretch")
            && eval.report.executed.iter().any(|name| name == "Polar Stretch1")
        {
            default_found = true;
            let diagonal = lines(&eval.entities)
                .into_iter()
                .find(|line| near(line.start.x, 1.8915075612767396))
                .expect("default state keeps the diagonal line");
            assert!(near(diagonal.start.y, 1.3560756052435181));
            assert!(near(diagonal.end.x, 9.266043810251986));
            assert!(near(diagonal.end.y, 8.699561242200055));
            assert!(circles(&eval.entities)
                .iter()
                .any(|c| near(c.center.x, 0.0) && near(c.center.y, 0.0) && near(c.radius, 5.0)));
        }
        if !eval.report.is_faithful()
            && eval.report.unsupported.iter().any(|name| name == "Polar Stretch")
        {
            rotated_found = true;
        }
    }
    assert!(default_found, "polar.dwg carries a default-state INSERT");
    assert!(rotated_found, "polar.dwg carries an angle-changed INSERT");
}

#[test]
fn real_polar_dwg_default_state_is_faithful() {
    assert_polar_dwg(&polar_dwg_document());
}

#[test]
fn real_polar_dwg_evaluation_survives_dxf_roundtrip() {
    let doc = polar_dwg_document();
    let dxf = DxfWriter::new(&doc).write_to_vec().unwrap();
    let roundtripped = DxfReader::from_reader(Cursor::new(dxf))
        .unwrap()
        .read()
        .unwrap();
    assert_polar_dwg(&roundtripped);
}

// ── Major-1 regression: unmodeled driving sources are never silent ──

#[test]
fn constraint_parameter_is_unsupported() {
    let (mut doc, def, xdict) = definition_fixture();
    add_line(&mut doc, def, Vector3::ZERO, Vector3::new(5.0, 0.0, 0.0));
    let constraint = add_object(
        &mut doc,
        xdict,
        DynamicBlockData::LinearConstraintParameter(BlockLinearConstraintParameter {
            constraint: BlockConstraintParameter {
                parameter: two_point(Vector3::ZERO, Vector3::new(5.0, 0.0, 0.0), 10, "d1"),
                ..Default::default()
            },
            expression_name: "d1".into(),
            value: 5.0,
            ..Default::default()
        }),
    );
    install_graph(&mut doc, xdict, &[constraint]);
    let insert = insert_def(&mut doc);

    let evaluation = doc.evaluate_dynamic_block(insert, &[]).unwrap();
    assert_eq!(evaluation.report.unsupported, vec!["d1"]);
    assert!(!evaluation.report.is_faithful());
    // Geometry is preserved, never silently transformed.
    let geometry = lines(&evaluation.entities);
    assert_eq!(geometry.len(), 1);
    assert!(near(geometry[0].end.x, 5.0));
}

#[test]
fn user_parameter_is_unsupported() {
    let (mut doc, def, xdict) = definition_fixture();
    add_line(&mut doc, def, Vector3::ZERO, Vector3::new(5.0, 0.0, 0.0));
    let user = add_object(
        &mut doc,
        xdict,
        DynamicBlockData::UserParameter(BlockUserParameter {
            parameter: one_point(Vector3::ZERO, 11, "u1"),
            ..Default::default()
        }),
    );
    install_graph(&mut doc, xdict, &[user]);
    let insert = insert_def(&mut doc);

    let evaluation = doc.evaluate_dynamic_block(insert, &[]).unwrap();
    assert_eq!(evaluation.report.unsupported, vec!["u1"]);
    assert!(!evaluation.report.is_faithful());
    assert_eq!(lines(&evaluation.entities).len(), 1);
}

#[test]
fn unknown_and_proxy_action_nodes_are_unsupported() {
    let (mut doc, def, xdict) = definition_fixture();
    add_line(&mut doc, def, Vector3::ZERO, Vector3::new(5.0, 0.0, 0.0));
    let unknown = add_object(&mut doc, xdict, DynamicBlockData::Unknown);
    let proxy = add_object(
        &mut doc,
        xdict,
        DynamicBlockData::ProxyNode(BlockEvalExpression::default()),
    );
    for (handle, name) in [
        (unknown, "ACDB_UNKNOWN_ACTION"),
        (proxy, "ACDB_DYNAMICBLOCKPROXYNODE"),
    ] {
        if let Some(ObjectType::DynamicBlock(object)) = doc.objects.get_mut(&handle) {
            object.dxf_name = name.into();
        }
    }
    install_graph(&mut doc, xdict, &[unknown, proxy]);
    let insert = insert_def(&mut doc);

    let evaluation = doc.evaluate_dynamic_block(insert, &[]).unwrap();
    assert_eq!(
        evaluation.report.unsupported,
        vec!["ACDB_UNKNOWN_ACTION", "ACDB_DYNAMICBLOCKPROXYNODE"]
    );
    assert!(!evaluation.report.is_faithful());
    assert_eq!(lines(&evaluation.entities).len(), 1);
}