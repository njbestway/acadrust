//! P0-1: XREF resolution / binding (`CadDocument::resolve_xrefs`).
//!
//! Covers bind/insert naming, host placeholder preservation, nested xrefs,
//! cycle/depth/unresolved/unloaded reporting, insert transforms, block and
//! attribute merging, dimension graphics blocks, and XCLIP clipping.

use acadrust::document::{XrefResolveOptions, XrefSkipReason};
use acadrust::entities::{
    AttributeDefinition, AttributeEntity, Block, BlockEnd, Circle, Dimension, DimensionAligned,
    Insert, Line, Text,
};
use acadrust::nested_copy::NestedCopyMode;
use acadrust::objects::{Dictionary, ObjectType, SpatialFilter};
use acadrust::tables::{BlockRecord, DimStyle, Layer, LineType, TextStyle};
use acadrust::types::{Handle, Vector2, Vector3};
use acadrust::{CadDocument, DxfWriter, EntityType};

// ── fixture helpers ──────────────────────────────────────────────

/// Child drawing: layer WALL, linetype DASH, one line (0,0)→(1,0).
fn child_with_line() -> CadDocument {
    let mut doc = CadDocument::new();
    let mut layer = Layer::new("WALL");
    layer.handle = doc.allocate_handle();
    doc.layers.add(layer).unwrap();
    let mut line_type = LineType::new("DASH");
    line_type.handle = doc.allocate_handle();
    doc.line_types.add(line_type).unwrap();
    let mut line = Line::from_points(Vector3::ZERO, Vector3::new(1.0, 0.0, 0.0));
    line.common.layer = "WALL".into();
    line.common.linetype = "DASH".into();
    doc.add_entity(EntityType::Line(line)).unwrap();
    doc
}

fn attach_xref(parent: &mut CadDocument, name: &str, path: &str) -> Handle {
    let mut record = BlockRecord::new(name);
    record.handle = parent.allocate_handle();
    record.flags.is_xref = true;
    record.xref_path = path.into();
    let handle = record.handle;
    parent.block_records.add(record).unwrap();
    handle
}

fn insert_xref(parent: &mut CadDocument, name: &str, point: Vector3) -> Handle {
    let insert = Insert::new(name, point);
    parent.add_entity(EntityType::Insert(insert)).unwrap()
}

fn add_child_block(doc: &mut CadDocument, name: &str) -> Handle {
    let mut record = BlockRecord::new(name);
    record.handle = doc.allocate_handle();
    record.flags.anonymous = name.starts_with('*');
    let handle = record.handle;
    doc.block_records.add(record).unwrap();
    let mut marker = Block::new(name, Vector3::ZERO);
    marker.common.owner_handle = handle;
    let marker_handle = doc.add_entity(EntityType::Block(marker)).unwrap();
    let mut end = BlockEnd::new();
    end.common.owner_handle = handle;
    let end_handle = doc.add_entity(EntityType::BlockEnd(end)).unwrap();
    let record = doc.block_records.get_mut(name).unwrap();
    record.block_entity_handle = marker_handle;
    record.block_end_handle = end_handle;
    handle
}

/// Attach a rectangular XCLIP boundary (block-space corners) to an INSERT.
fn attach_rect_clip(parent: &mut CadDocument, insert: Handle, min: Vector2, max: Vector2) {
    let xdic_handle = parent.allocate_handle();
    let filter_dict_handle = parent.allocate_handle();
    let spatial_handle = parent.allocate_handle();
    let mut xdic = Dictionary::new();
    xdic.handle = xdic_handle;
    xdic.owner = insert;
    xdic.add_entry("ACAD_FILTER", filter_dict_handle);
    let mut filter_dict = Dictionary::new();
    filter_dict.handle = filter_dict_handle;
    filter_dict.owner = xdic_handle;
    filter_dict.add_entry("SPATIAL", spatial_handle);
    let mut filter = SpatialFilter::new();
    filter.handle = spatial_handle;
    filter.owner = filter_dict_handle;
    filter.boundary_points = vec![min, max];
    filter.display_enabled = true;
    parent
        .objects
        .insert(xdic_handle, ObjectType::Dictionary(xdic));
    parent
        .objects
        .insert(filter_dict_handle, ObjectType::Dictionary(filter_dict));
    parent
        .objects
        .insert(spatial_handle, ObjectType::SpatialFilter(filter));
    parent
        .get_entity_mut(insert)
        .unwrap()
        .common_mut()
        .xdictionary_handle = Some(xdic_handle);
}

fn block_entities(doc: &CadDocument, block_name: &str) -> Vec<EntityType> {
    let owner = doc.block_records.get(block_name).unwrap().handle;
    doc.entities()
        .filter(|e| e.common().owner_handle == owner)
        .cloned()
        .collect()
}

fn near(a: f64, b: f64) -> bool {
    (a - b).abs() < 1e-9
}

// ── naming modes ─────────────────────────────────────────────────

#[test]
fn bind_renames_symbols_and_clears_xref_status() {
    let mut parent = CadDocument::new();
    let br = attach_xref(&mut parent, "XREF1", "child.dwg");
    let insert = insert_xref(&mut parent, "XREF1", Vector3::new(5.0, 5.0, 0.0));
    let mut resolver =
        |path: &str, _: &CadDocument| (path == "child.dwg").then(child_with_line);
    let report = parent.resolve_xrefs(&mut resolver);

    assert_eq!(report.resolved.len(), 1);
    assert!(report.skipped.is_empty());
    assert!(report.resolved[0].entities_added >= 1);
    assert!(parent.layers.get("XREF1$0$WALL").is_some());
    assert!(parent.line_types.get("XREF1$0$DASH").is_some());

    let record = parent.block_records.get("XREF1").unwrap();
    assert!(!record.flags.is_xref);
    assert!(record.xref_path.is_empty());
    assert!(!record.entity_handles.is_empty());

    let merged = block_entities(&parent, "XREF1");
    let line = merged
        .iter()
        .find_map(|e| match e {
            EntityType::Line(l) => Some(l),
            _ => None,
        })
        .expect("merged line");
    assert_eq!(line.common.layer, "XREF1$0$WALL");
    assert_eq!(line.common.linetype, "XREF1$0$DASH");
    assert_eq!(
        line.common.layer_handle,
        Some(parent.layers.get("XREF1$0$WALL").unwrap().handle)
    );
    assert_eq!(line.common.owner_handle, br);
    // The referencing INSERT keeps its identity.
    assert!(parent.get_entity_arc(insert).is_some());
}

#[test]
fn insert_mode_uses_plain_names() {
    let mut parent = CadDocument::new();
    attach_xref(&mut parent, "XREF1", "child.dwg");
    insert_xref(&mut parent, "XREF1", Vector3::ZERO);
    let mut resolver =
        |path: &str, _: &CadDocument| (path == "child.dwg").then(child_with_line);
    let options = XrefResolveOptions {
        mode: NestedCopyMode::Insert,
        ..Default::default()
    };
    parent.resolve_xrefs_with(&mut resolver, &options);

    assert!(parent.layers.get("WALL").is_some());
    assert!(parent.layers.get("XREF1$0$WALL").is_none());
    let line = block_entities(&parent, "XREF1")
        .into_iter()
        .find_map(|e| match e {
            EntityType::Line(l) => Some(l),
            _ => None,
        })
        .unwrap();
    assert_eq!(line.common.layer, "WALL");
    assert_eq!(line.common.linetype, "DASH");
}

#[test]
fn insert_mode_reuses_existing_host_definitions() {
    let mut parent = CadDocument::new();
    let mut host_layer = Layer::new("WALL");
    host_layer.handle = parent.allocate_handle();
    let host_handle = host_layer.handle;
    parent.layers.add(host_layer).unwrap();
    attach_xref(&mut parent, "XREF1", "child.dwg");
    insert_xref(&mut parent, "XREF1", Vector3::ZERO);
    let mut resolver =
        |path: &str, _: &CadDocument| (path == "child.dwg").then(child_with_line);
    let options = XrefResolveOptions {
        mode: NestedCopyMode::Insert,
        ..Default::default()
    };
    parent.resolve_xrefs_with(&mut resolver, &options);

    assert_eq!(parent.layers.get("WALL").unwrap().handle, host_handle);
    let line = block_entities(&parent, "XREF1")
        .into_iter()
        .find_map(|e| match e {
            EntityType::Line(l) => Some(l),
            _ => None,
        })
        .unwrap();
    assert_eq!(line.common.layer_handle, Some(host_handle));
}

#[test]
fn bind_preserves_host_placeholder_and_remaps_host_entities() {
    let mut parent = CadDocument::new();
    let mut placeholder = Layer::new("XREF1|WALL");
    placeholder.handle = parent.allocate_handle();
    placeholder.flags.xref_dependent = true;
    let placeholder_handle = placeholder.handle;
    parent.layers.add(placeholder).unwrap();
    // A host entity already references the placeholder name.
    let mut host_text = Text::new();
    host_text.value = "HOST".into();
    host_text.common.layer = "XREF1|WALL".into();
    let text_handle = parent.add_entity(EntityType::Text(host_text)).unwrap();

    attach_xref(&mut parent, "XREF1", "child.dwg");
    insert_xref(&mut parent, "XREF1", Vector3::ZERO);
    let mut resolver =
        |path: &str, _: &CadDocument| (path == "child.dwg").then(child_with_line);
    parent.resolve_xrefs(&mut resolver);

    assert!(parent.layers.get("XREF1|WALL").is_none());
    let renamed = parent.layers.get("XREF1$0$WALL").unwrap();
    assert_eq!(renamed.handle, placeholder_handle);
    assert!(!renamed.flags.xref_dependent);
    let text = parent.get_entity_arc(text_handle).unwrap();
    assert_eq!(text.common().layer, "XREF1$0$WALL");
    let line = block_entities(&parent, "XREF1")
        .into_iter()
        .find_map(|e| match e {
            EntityType::Line(l) => Some(l),
            _ => None,
        })
        .unwrap();
    assert_eq!(line.common.layer, "XREF1$0$WALL");
    assert_eq!(line.common.layer_handle, Some(placeholder_handle));
}

#[test]
fn bind_collision_avoids_existing_dollar_names() {
    let mut parent = CadDocument::new();
    let mut existing = Layer::new("XREF1$0$WALL");
    existing.handle = parent.allocate_handle();
    parent.layers.add(existing).unwrap();
    attach_xref(&mut parent, "XREF1", "child.dwg");
    insert_xref(&mut parent, "XREF1", Vector3::ZERO);
    let mut resolver =
        |path: &str, _: &CadDocument| (path == "child.dwg").then(child_with_line);
    parent.resolve_xrefs(&mut resolver);
    assert!(parent.layers.get("XREF1$1$WALL").is_some());
}

#[test]
fn text_styles_and_dim_styles_are_rehosted() {
    let mut child = CadDocument::new();
    let mut style = TextStyle::new("TXT");
    style.handle = child.allocate_handle();
    child.text_styles.add(style).unwrap();
    let mut text = Text::new();
    text.value = "CHILD".into();
    text.style = "TXT".into();
    child.add_entity(EntityType::Text(text)).unwrap();

    let mut parent = CadDocument::new();
    attach_xref(&mut parent, "XREF1", "child.dwg");
    insert_xref(&mut parent, "XREF1", Vector3::ZERO);
    let mut resolver = |path: &str, _: &CadDocument| {
        if path == "child.dwg" {
            Some(child.clone())
        } else {
            None
        }
    };
    parent.resolve_xrefs(&mut resolver);
    assert!(parent.text_styles.get("XREF1$0$TXT").is_some());
    let merged = block_entities(&parent, "XREF1")
        .into_iter()
        .find_map(|e| match e {
            EntityType::Text(t) => Some(t),
            _ => None,
        })
        .unwrap();
    assert_eq!(merged.style, "XREF1$0$TXT");
}

// ── skip reporting ───────────────────────────────────────────────

#[test]
fn unresolved_reference_is_skipped_and_cached() {
    let mut parent = CadDocument::new();
    attach_xref(&mut parent, "X1", "missing.dwg");
    attach_xref(&mut parent, "X2", "missing.dwg");
    let mut calls = 0;
    let mut resolver = |_: &str, _: &CadDocument| {
        calls += 1;
        None
    };
    let report = parent.resolve_xrefs(&mut resolver);
    assert_eq!(calls, 1, "failed paths are cached");
    assert!(report.resolved.is_empty());
    assert_eq!(report.skipped.len(), 2);
    assert!(report
        .skipped
        .iter()
        .all(|s| s.reason == XrefSkipReason::Unresolved));
    assert!(parent.block_records.get("X1").unwrap().flags.is_xref);
}

#[test]
fn unloaded_reference_is_not_loaded() {
    let mut parent = CadDocument::new();
    let br = attach_xref(&mut parent, "X1", "child.dwg");
    parent.block_records.get_mut("X1").unwrap().flags.is_xref_unloaded = true;
    let mut resolver = |_: &str, _: &CadDocument| -> Option<CadDocument> {
        panic!("unloaded xref must not be resolved");
    };
    let report = parent.resolve_xrefs(&mut resolver);
    assert_eq!(report.skipped.len(), 1);
    assert_eq!(report.skipped[0].reason, XrefSkipReason::Unloaded);
    assert!(parent.block_records.get("X1").unwrap().flags.is_xref);
    let _ = br;
}

#[test]
fn cyclic_reference_chain_is_detected() {
    let mut parent = CadDocument::new();
    attach_xref(&mut parent, "A", "a.dwg");
    let mut resolver = |path: &str, _: &CadDocument| {
        if path == "a.dwg" {
            let mut child = CadDocument::new();
            attach_xref(&mut child, "SELF", "a.dwg");
            Some(child)
        } else {
            None
        }
    };
    let report = parent.resolve_xrefs(&mut resolver);
    assert_eq!(report.resolved.len(), 1);
    assert_eq!(report.skipped.len(), 1);
    assert_eq!(report.skipped[0].reason, XrefSkipReason::Cycle);
}

#[test]
fn depth_limit_stops_recursion() {
    let mut parent = CadDocument::new();
    attach_xref(&mut parent, "A", "a.dwg");
    let mut resolver = |path: &str, _: &CadDocument| match path {
        "a.dwg" => {
            let mut child = CadDocument::new();
            attach_xref(&mut child, "B", "b.dwg");
            Some(child)
        }
        "b.dwg" => Some(child_with_line()),
        _ => None,
    };
    let options = XrefResolveOptions {
        max_depth: 1,
        ..Default::default()
    };
    let report = parent.resolve_xrefs_with(&mut resolver, &options);
    assert_eq!(report.resolved.len(), 1);
    assert_eq!(report.skipped.len(), 1);
    assert_eq!(report.skipped[0].reason, XrefSkipReason::DepthLimit);
}

// ── nesting, transforms, blocks ──────────────────────────────────

#[test]
fn nested_xref_symbols_carry_both_prefixes() {
    let mut parent = CadDocument::new();
    attach_xref(&mut parent, "A", "a.dwg");
    insert_xref(&mut parent, "A", Vector3::ZERO);
    let mut resolver = |path: &str, _: &CadDocument| match path {
        "a.dwg" => {
            let mut child = CadDocument::new();
            attach_xref(&mut child, "B", "b.dwg");
            insert_xref(&mut child, "B", Vector3::ZERO);
            Some(child)
        }
        "b.dwg" => Some(child_with_line()),
        _ => None,
    };
    let report = parent.resolve_xrefs(&mut resolver);
    assert_eq!(report.resolved.len(), 2);
    assert!(parent.layers.get("A$0$B$0$WALL").is_some());
    let has_line = parent.entities().any(|e| {
        matches!(e, EntityType::Line(l) if l.common.layer == "A$0$B$0$WALL")
    });
    assert!(has_line);
}

#[test]
fn insert_transform_still_places_merged_geometry() {
    let mut parent = CadDocument::new();
    attach_xref(&mut parent, "XREF1", "child.dwg");
    let insert = Insert::new("XREF1", Vector3::new(10.0, 20.0, 0.0))
        .with_scale(2.0, 2.0, 1.0)
        .with_rotation(std::f64::consts::FRAC_PI_2);
    let insert_handle = parent.add_entity(EntityType::Insert(insert)).unwrap();
    let mut resolver =
        |path: &str, _: &CadDocument| (path == "child.dwg").then(child_with_line);
    parent.resolve_xrefs(&mut resolver);

    let merged_insert = (*parent.get_entity_arc(insert_handle).unwrap()).clone();
    let parts = parent.explode_entity(&merged_insert);
    let line = parts
        .iter()
        .find_map(|e| match e {
            EntityType::Line(l) => Some(l),
            _ => None,
        })
        .expect("exploded line");
    // (0,0)→(1,0) scaled ×2, rotated 90°, moved to (10,20).
    assert!(near(line.start.x, 10.0) && near(line.start.y, 20.0));
    assert!(near(line.end.x, 10.0) && near(line.end.y, 22.0));
}

#[test]
fn child_blocks_and_attributes_are_merged() {
    let mut child = CadDocument::new();
    let block = add_child_block(&mut child, "B");
    let mut circle = Circle::new();
    circle.radius = 0.5;
    circle.common.owner_handle = block;
    child.add_entity(EntityType::Circle(circle)).unwrap();
    let mut attdef =
        AttributeDefinition::new("TAG".into(), "prompt".into(), "default".into());
    attdef.height = 0.5;
    attdef.common.owner_handle = block;
    child.add_entity(EntityType::AttributeDefinition(attdef.clone())).unwrap();

    let mut insert = Insert::new("B", Vector3::new(1.0, 2.0, 0.0));
    insert.common.owner_handle = child.header.model_space_block_handle;
    let insert_handle = child.add_entity(EntityType::Insert(insert)).unwrap();
    let mut attrib = AttributeEntity::from_definition(&attdef, Some("V".into()));
    attrib.common.owner_handle = insert_handle;
    child.add_entity(EntityType::AttributeEntity(attrib)).unwrap();

    let mut parent = CadDocument::new();
    attach_xref(&mut parent, "XREF1", "child.dwg");
    insert_xref(&mut parent, "XREF1", Vector3::ZERO);
    let mut resolver = |path: &str, _: &CadDocument| {
        if path == "child.dwg" {
            Some(child.clone())
        } else {
            None
        }
    };
    let report = parent.resolve_xrefs(&mut resolver);
    assert!(report.resolved[0].blocks_merged >= 1);
    assert!(parent.block_records.get("XREF1$0$B").is_some());

    let merged_insert = parent
        .entities()
        .find_map(|e| match e {
            EntityType::Insert(i) if i.block_name == "XREF1$0$B" => Some(i.common.handle),
            _ => None,
        })
        .expect("merged insert");
    let attrib = parent
        .entities()
        .find_map(|e| match e {
            EntityType::AttributeEntity(a) if a.common.owner_handle == merged_insert => Some(a),
            _ => None,
        })
        .expect("merged attribute");
    assert_eq!(attrib.value, "V");
    let block_geometry = block_entities(&parent, "XREF1$0$B");
    assert!(block_geometry
        .iter()
        .any(|e| matches!(e, EntityType::Circle(_))));
    assert!(block_geometry
        .iter()
        .any(|e| matches!(e, EntityType::AttributeDefinition(_))));
}

#[test]
fn dimension_graphics_block_and_style_are_merged() {
    let mut child = CadDocument::new();
    let mut dim_style = DimStyle::new("DS");
    dim_style.handle = child.allocate_handle();
    child.dim_styles.add(dim_style).unwrap();
    let graphics = add_child_block(&mut child, "*D1");
    let mut line = Line::from_points(Vector3::ZERO, Vector3::new(1.0, 0.0, 0.0));
    line.common.owner_handle = graphics;
    child.add_entity(EntityType::Line(line)).unwrap();
    let mut dimension = DimensionAligned::new(Vector3::ZERO, Vector3::new(1.0, 0.0, 0.0));
    dimension.base.block_name = "*D1".into();
    dimension.base.style_name = "DS".into();
    child
        .add_entity(EntityType::Dimension(Box::new(Dimension::Aligned(dimension))))
        .unwrap();

    let mut parent = CadDocument::new();
    attach_xref(&mut parent, "XREF1", "child.dwg");
    insert_xref(&mut parent, "XREF1", Vector3::ZERO);
    let mut resolver = |path: &str, _: &CadDocument| {
        if path == "child.dwg" {
            Some(child.clone())
        } else {
            None
        }
    };
    parent.resolve_xrefs(&mut resolver);

    assert!(parent.dim_styles.get("XREF1$0$DS").is_some());
    let merged = parent
        .entities()
        .find_map(|e| match e {
            EntityType::Dimension(d) => Some(d),
            _ => None,
        })
        .expect("merged dimension");
    assert_eq!(merged.base().style_name, "XREF1$0$DS");
    assert!(merged.base().block_name.starts_with("*X"));
    assert!(parent.block_records.get(&merged.base().block_name).is_some());
}

#[test]
fn two_instances_of_one_file_get_independent_symbols() {
    let mut parent = CadDocument::new();
    attach_xref(&mut parent, "X1", "child.dwg");
    attach_xref(&mut parent, "X2", "child.dwg");
    insert_xref(&mut parent, "X1", Vector3::ZERO);
    insert_xref(&mut parent, "X2", Vector3::new(10.0, 0.0, 0.0));
    let mut resolver =
        |path: &str, _: &CadDocument| (path == "child.dwg").then(child_with_line);
    let report = parent.resolve_xrefs(&mut resolver);
    assert_eq!(report.resolved.len(), 2);
    assert_eq!(report.entities_added(), 2);
    assert!(parent.layers.get("X1$0$WALL").is_some());
    assert!(parent.layers.get("X2$0$WALL").is_some());
    assert!(!parent.block_records.get("X1").unwrap().flags.is_xref);
    assert!(!parent.block_records.get("X2").unwrap().flags.is_xref);
}

#[test]
fn inline_attributes_are_rehosted() {
    let mut child = CadDocument::new();
    let mut layer = Layer::new("WALL");
    layer.handle = child.allocate_handle();
    child.layers.add(layer).unwrap();
    let mut style = TextStyle::new("TXT");
    style.handle = child.allocate_handle();
    child.text_styles.add(style).unwrap();
    let mut insert = Insert::new("*Model_Space", Vector3::ZERO);
    insert.block_name = "B".into();
    let block = add_child_block(&mut child, "B");
    let _ = block;
    let mut attdef =
        AttributeDefinition::new("TAG".into(), "prompt".into(), "default".into());
    attdef.height = 0.5;
    attdef.text_style = "TXT".into();
    let mut attrib = AttributeEntity::from_definition(&attdef, Some("V".into()));
    attrib.common.layer = "WALL".into();
    attrib.insertion_point = Vector3::new(1.0, 1.0, 0.0);
    insert.attributes.push(attrib);
    child.add_entity(EntityType::Insert(insert)).unwrap();

    let mut parent = CadDocument::new();
    attach_xref(&mut parent, "XREF1", "child.dwg");
    insert_xref(&mut parent, "XREF1", Vector3::ZERO);
    let mut resolver = |path: &str, _: &CadDocument| {
        if path == "child.dwg" {
            Some(child.clone())
        } else {
            None
        }
    };
    parent.resolve_xrefs(&mut resolver);
    let merged = parent
        .entities()
        .find_map(|e| match e {
            EntityType::Insert(i) if i.block_name == "XREF1$0$B" => Some(i),
            _ => None,
        })
        .expect("merged insert");
    assert_eq!(merged.attributes.len(), 1);
    let attrib = &merged.attributes[0];
    assert_eq!(attrib.value, "V");
    assert_eq!(attrib.common.layer, "XREF1$0$WALL");
    assert_eq!(attrib.text_style, "XREF1$0$TXT");
    assert_eq!(attrib.common.owner_handle, merged.common.handle);
    assert!(!attrib.common.handle.is_null());
}

#[test]
fn resolved_document_survives_dwg_roundtrip() {
    use std::io::Cursor;
    let mut parent = CadDocument::new();
    attach_xref(&mut parent, "XREF1", "child.dwg");
    insert_xref(&mut parent, "XREF1", Vector3::new(5.0, 5.0, 0.0));
    let mut resolver =
        |path: &str, _: &CadDocument| (path == "child.dwg").then(child_with_line);
    parent.resolve_xrefs(&mut resolver);

    let bytes = acadrust::DwgWriter::write_to_vec(&parent).expect("DWG write");
    let rt = acadrust::DwgReader::from_stream(Cursor::new(bytes))
        .read()
        .expect("DWG read");
    assert!(rt.layers.get("XREF1$0$WALL").is_some());
    let record = rt.block_records.get("XREF1").unwrap();
    assert!(!record.flags.is_xref);
    assert!(!record.entity_handles.is_empty());
    let has_line = rt.entities().any(|e| {
        matches!(e, EntityType::Line(l) if l.common.layer == "XREF1$0$WALL")
    });
    assert!(has_line);
}

// ── XCLIP ────────────────────────────────────────────────────────

fn clip_child() -> CadDocument {
    let mut doc = CadDocument::new();
    let mut crossing = Line::from_points(Vector3::ZERO, Vector3::new(10.0, 0.0, 0.0));
    crossing.common.layer = "0".into();
    doc.add_entity(EntityType::Line(crossing)).unwrap();
    let outside = Line::from_points(
        Vector3::new(100.0, 100.0, 0.0),
        Vector3::new(110.0, 100.0, 0.0),
    );
    doc.add_entity(EntityType::Line(outside)).unwrap();
    let mut circle = Circle::new();
    circle.center = Vector3::new(1.0, 1.0, 0.0);
    circle.radius = 0.25;
    doc.add_entity(EntityType::Circle(circle)).unwrap();
    doc
}

#[test]
fn xclip_rectangle_clips_crossing_geometry() {
    let mut parent = CadDocument::new();
    attach_xref(&mut parent, "XREF1", "child.dwg");
    let insert = insert_xref(&mut parent, "XREF1", Vector3::ZERO);
    attach_rect_clip(
        &mut parent,
        insert,
        Vector2::new(0.0, 0.0),
        Vector2::new(2.0, 2.0),
    );
    let mut resolver = |path: &str, _: &CadDocument| (path == "child.dwg").then(clip_child);
    let report = parent.resolve_xrefs(&mut resolver);
    assert_eq!(report.resolved[0].clipped_inserts, 1);

    let redirected = parent.get_entity_arc(insert).unwrap();
    let clipped_name = match &*redirected {
        EntityType::Insert(i) => i.block_name.clone(),
        _ => panic!("insert kept"),
    };
    assert!(clipped_name.starts_with("*X"));
    let geometry = block_entities(&parent, &clipped_name);
    let lines: Vec<&Line> = geometry
        .iter()
        .filter_map(|e| match e {
            EntityType::Line(l) => Some(l),
            _ => None,
        })
        .collect();
    assert_eq!(lines.len(), 1, "outside line dropped, crossing line kept");
    assert!(near(lines[0].start.x, 0.0) && near(lines[0].end.x, 2.0));
    assert!(geometry.iter().any(|e| matches!(e, EntityType::Circle(c) if near(c.radius, 0.25))));
    // The unclipped source block keeps the full geometry for other INSERTs.
    assert_eq!(block_entities(&parent, "XREF1").len(), 3);
}

#[test]
fn xclip_keeps_inside_text_and_drops_outside_text() {
    let mut child = CadDocument::new();
    let mut inside = Text::new();
    inside.value = "IN".into();
    inside.insertion_point = Vector3::new(1.0, 1.0, 0.0);
    inside.height = 0.5;
    child.add_entity(EntityType::Text(inside)).unwrap();
    let mut outside = Text::new();
    outside.value = "OUT".into();
    outside.insertion_point = Vector3::new(5.0, 5.0, 0.0);
    outside.height = 0.5;
    child.add_entity(EntityType::Text(outside)).unwrap();

    let mut parent = CadDocument::new();
    attach_xref(&mut parent, "XREF1", "child.dwg");
    let insert = insert_xref(&mut parent, "XREF1", Vector3::ZERO);
    attach_rect_clip(
        &mut parent,
        insert,
        Vector2::new(0.0, 0.0),
        Vector2::new(2.0, 2.0),
    );
    let mut resolver = |path: &str, _: &CadDocument| {
        if path == "child.dwg" {
            Some(child.clone())
        } else {
            None
        }
    };
    parent.resolve_xrefs(&mut resolver);
    let redirected = parent.get_entity_arc(insert).unwrap();
    let clipped_name = match &*redirected {
        EntityType::Insert(i) => i.block_name.clone(),
        _ => panic!("insert kept"),
    };
    let geometry = block_entities(&parent, &clipped_name);
    let texts: Vec<&Text> = geometry
        .iter()
        .filter_map(|e| match e {
            EntityType::Text(t) => Some(t),
            _ => None,
        })
        .collect();
    assert_eq!(texts.len(), 1);
    assert_eq!(texts[0].value, "IN");
}

#[test]
fn clip_option_disabled_keeps_original_block() {
    let mut parent = CadDocument::new();
    attach_xref(&mut parent, "XREF1", "child.dwg");
    let insert = insert_xref(&mut parent, "XREF1", Vector3::ZERO);
    attach_rect_clip(
        &mut parent,
        insert,
        Vector2::new(0.0, 0.0),
        Vector2::new(2.0, 2.0),
    );
    let mut resolver = |path: &str, _: &CadDocument| (path == "child.dwg").then(clip_child);
    let options = XrefResolveOptions {
        clip: false,
        ..Default::default()
    };
    let report = parent.resolve_xrefs_with(&mut resolver, &options);
    assert_eq!(report.resolved[0].clipped_inserts, 0);
    let kept = parent.get_entity_arc(insert).unwrap();
    match &*kept {
        EntityType::Insert(i) => assert_eq!(i.block_name, "XREF1"),
        _ => panic!("insert kept"),
    }
}

#[test]
fn xclip_polygon_boundary_is_honoured() {
    let mut parent = CadDocument::new();
    attach_xref(&mut parent, "XREF1", "child.dwg");
    let insert = insert_xref(&mut parent, "XREF1", Vector3::ZERO);
    // Triangular boundary covering only the lower-left half of the rect clip.
    let xdic_handle = parent.allocate_handle();
    let filter_dict_handle = parent.allocate_handle();
    let spatial_handle = parent.allocate_handle();
    let mut xdic = Dictionary::new();
    xdic.handle = xdic_handle;
    xdic.owner = insert;
    xdic.add_entry("ACAD_FILTER", filter_dict_handle);
    let mut filter_dict = Dictionary::new();
    filter_dict.handle = filter_dict_handle;
    filter_dict.owner = xdic_handle;
    filter_dict.add_entry("SPATIAL", spatial_handle);
    let mut filter = SpatialFilter::new();
    filter.handle = spatial_handle;
    filter.owner = filter_dict_handle;
    filter.boundary_points = vec![
        Vector2::new(0.0, 0.0),
        Vector2::new(2.0, 0.0),
        Vector2::new(0.0, 2.0),
    ];
    filter.display_enabled = true;
    parent
        .objects
        .insert(xdic_handle, ObjectType::Dictionary(xdic));
    parent
        .objects
        .insert(filter_dict_handle, ObjectType::Dictionary(filter_dict));
    parent
        .objects
        .insert(spatial_handle, ObjectType::SpatialFilter(filter));
    parent
        .get_entity_mut(insert)
        .unwrap()
        .common_mut()
        .xdictionary_handle = Some(xdic_handle);

    let mut resolver = |path: &str, _: &CadDocument| (path == "child.dwg").then(clip_child);
    let report = parent.resolve_xrefs(&mut resolver);
    assert_eq!(report.resolved[0].clipped_inserts, 1);
    let redirected = parent.get_entity_arc(insert).unwrap();
    let clipped_name = match &*redirected {
        EntityType::Insert(i) => i.block_name.clone(),
        _ => panic!("insert kept"),
    };
    let geometry = block_entities(&parent, &clipped_name);
    // Circle at (1,1) lies outside the triangle x+y<=2 → discretised or gone;
    // the crossing line keeps only its inside portion (0,0)→(2,0).
    let lines: Vec<&Line> = geometry
        .iter()
        .filter_map(|e| match e {
            EntityType::Line(l) => Some(l),
            _ => None,
        })
        .collect();
    assert!(lines
        .iter()
        .any(|l| near(l.start.x, 0.0) && near(l.end.x, 2.0) && near(l.start.y, 0.0)));
}

// ── Major-2/3 regression: no silent geometry / reference loss ─────

#[test]
fn xclip_retains_minsert_and_counts_it() {
    // Child: block B with one line, referenced by a MINSERT (which explodes
    // to nothing) plus a plain crossing line.
    let mut child = CadDocument::new();
    let block = add_child_block(&mut child, "B");
    let mut member = Line::from_points(Vector3::ZERO, Vector3::new(1.0, 0.0, 0.0));
    member.common.owner_handle = block;
    child.add_entity(EntityType::Line(member)).unwrap();
    let mut minsert = Insert::new("B", Vector3::new(0.5, 0.5, 0.0));
    minsert.column_count = 2;
    minsert.row_count = 1;
    minsert.column_spacing = 1.0;
    child.add_entity(EntityType::Insert(minsert)).unwrap();
    let crossing = Line::from_points(Vector3::ZERO, Vector3::new(10.0, 0.0, 0.0));
    child.add_entity(EntityType::Line(crossing)).unwrap();

    let mut parent = CadDocument::new();
    attach_xref(&mut parent, "XREF1", "child.dwg");
    let insert = insert_xref(&mut parent, "XREF1", Vector3::ZERO);
    attach_rect_clip(
        &mut parent,
        insert,
        Vector2::new(0.0, 0.0),
        Vector2::new(2.0, 2.0),
    );
    let mut resolver = |path: &str, _: &CadDocument| {
        if path == "child.dwg" {
            Some(child.clone())
        } else {
            None
        }
    };
    let report = parent.resolve_xrefs(&mut resolver);
    assert_eq!(report.resolved[0].clipped_inserts, 1);
    // The MINSERT cannot be flattened for clipping: it must be retained and
    // counted, never silently dropped from the clipped copy.
    assert!(report.resolved[0].clip_retained >= 1);
    let redirected = parent.get_entity_arc(insert).unwrap();
    let clipped_name = match &*redirected {
        EntityType::Insert(i) => i.block_name.clone(),
        _ => panic!("insert kept"),
    };
    let geometry = block_entities(&parent, &clipped_name);
    assert!(geometry.iter().any(|e| matches!(
        e,
        EntityType::Insert(i) if i.block_name == "XREF1$0$B" && i.is_minsert()
    )));
}

#[test]
fn bind_renames_placeholder_layer_linetype_reference() {
    let mut parent = CadDocument::new();
    let mut placeholder_layer = Layer::new("XREF1|WALL");
    placeholder_layer.handle = parent.allocate_handle();
    placeholder_layer.flags.xref_dependent = true;
    placeholder_layer.line_type = "XREF1|DASH".into();
    parent.layers.add(placeholder_layer).unwrap();
    let mut placeholder_line = LineType::new("XREF1|DASH");
    placeholder_line.handle = parent.allocate_handle();
    placeholder_line.xref_dependent = true;
    parent.line_types.add(placeholder_line).unwrap();

    attach_xref(&mut parent, "XREF1", "child.dwg");
    insert_xref(&mut parent, "XREF1", Vector3::ZERO);
    let mut resolver =
        |path: &str, _: &CadDocument| (path == "child.dwg").then(child_with_line);
    parent.resolve_xrefs(&mut resolver);

    assert!(parent.line_types.get("XREF1|DASH").is_none());
    assert!(parent.line_types.get("XREF1$0$DASH").is_some());
    let renamed = parent.layers.get("XREF1$0$WALL").unwrap();
    // The renamed placeholder layer must not keep pointing at the vanished
    // placeholder linetype name.
    assert_eq!(renamed.line_type, "XREF1$0$DASH");
}

#[test]
fn cli_resolve_xref_anchors_nested_paths_at_parent_directory() {
    // Major-5 regression: root.dxf references sub/child.dxf, which in turn
    // references grand.dxf relative to its *own* directory (sub/), not the
    // root input directory.
    let dir = std::env::temp_dir().join(format!("p01_xref_nested_{}", std::process::id()));
    let sub = dir.join("sub");
    std::fs::create_dir_all(&sub).unwrap();

    let mut grand = CadDocument::new();
    let mut layer = Layer::new("GRANDLAYER");
    layer.handle = grand.allocate_handle();
    grand.layers.add(layer).unwrap();
    let mut line = Line::from_points(Vector3::ZERO, Vector3::new(1.0, 0.0, 0.0));
    line.common.layer = "GRANDLAYER".into();
    grand.add_entity(EntityType::Line(line)).unwrap();
    std::fs::write(
        sub.join("grand.dxf"),
        DxfWriter::new(&grand).write_to_vec().unwrap(),
    )
    .unwrap();

    let mut child = CadDocument::new();
    attach_xref(&mut child, "GCHILD", "grand.dxf");
    insert_xref(&mut child, "GCHILD", Vector3::ZERO);
    std::fs::write(
        sub.join("child.dxf"),
        DxfWriter::new(&child).write_to_vec().unwrap(),
    )
    .unwrap();

    let mut root = CadDocument::new();
    attach_xref(&mut root, "CHILD", "sub/child.dxf");
    insert_xref(&mut root, "CHILD", Vector3::ZERO);
    let input = dir.join("root.dxf");
    std::fs::write(&input, DxfWriter::new(&root).write_to_vec().unwrap()).unwrap();

    let out = dir.join("out");
    let bin = env!("CARGO_BIN_EXE_dxf2json");
    let status = std::process::Command::new(bin)
        .args([
            "-i",
            input.to_str().unwrap(),
            "-o",
            out.to_str().unwrap(),
            "-q",
            "--resolve-xref",
        ])
        .status()
        .unwrap();
    assert!(status.success());
    let merged_layer = std::fs::read_dir(&out)
        .unwrap()
        .filter_map(|entry| entry.ok())
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .find(|name| name.contains("GRANDLAYER"));
    assert!(
        merged_layer.is_some(),
        "nested xref geometry must reach the export"
    );
    std::fs::remove_dir_all(&dir).ok();
}