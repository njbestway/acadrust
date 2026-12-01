//! P0-4: field refresh pipeline (`CadDocument::refresh_fields`).
//!
//! The evaluation engine (AcObjProp object properties, AcVar named fields,
//! AcExpr formulas) already existed; these tests cover the document-level
//! refresh that rewrites the cached host text, keeps the cache when a field
//! cannot be fully evaluated, and the opt-in `dxf2json --eval-fields` wiring.

use std::f64::consts::PI;
use std::io::Cursor;

use acadrust::entities::{AttributeDefinition, AttributeEntity, Circle, Insert, Line, MText, Text};
use acadrust::fields::{FieldContext, NewField};
use acadrust::types::{Handle, Vector3};
use acadrust::{CadDocument, DxfReader, DxfWriter, EntityType};

struct Context;

impl FieldContext for Context {
    fn now_julian(&self) -> f64 {
        2460000.0
    }
}

/// An MTEXT host in model space carrying one child field.
fn host_with_field(doc: &mut CadDocument, code: &str, cached: &str, objects: Vec<Handle>) -> Handle {
    let mut mtext = MText::new();
    mtext.common.owner_handle = doc.header.model_space_block_handle;
    let host = doc.add_entity(EntityType::MText(Box::new(mtext))).unwrap();
    let mut field = NewField::new(code, cached);
    field.objects = objects;
    doc.set_text_field(host, "%<\\_FldIdx 0>%", vec![field])
        .unwrap();
    host
}

fn mtext_value(doc: &CadDocument, host: Handle) -> String {
    match doc.get_entity(host).unwrap() {
        EntityType::MText(m) => m.value.clone(),
        _ => panic!("expected MTEXT"),
    }
}

const AREA_CODE: &str = "\\AcObjProp Object(%<\\_ObjIdx 0>%).Area \\f \"%lu2%pr2\"";

/// Circle r=2 + an MTEXT whose area field still shows a stale cache.
fn area_fixture() -> (CadDocument, Handle, Handle) {
    let mut doc = CadDocument::new();
    let circle = doc
        .add_entity(EntityType::Circle(Circle::from_center_radius(
            Vector3::ZERO,
            2.0,
        )))
        .unwrap();
    let host = host_with_field(&mut doc, AREA_CODE, "stale", vec![circle]);
    (doc, host, circle)
}

#[test]
fn area_field_refresh_replaces_cached_text() {
    let (mut doc, host, _circle) = area_fixture();
    assert_eq!(mtext_value(&doc, host), "stale");
    let report = doc.refresh_fields(&Context);
    assert_eq!(report.refreshed, vec![host]);
    assert!(report.kept.is_empty());
    assert_eq!(mtext_value(&doc, host), format!("{:.2}", 4.0 * PI));
}

#[test]
fn refresh_survives_dxf_roundtrip() {
    let (doc, host, _circle) = area_fixture();
    let dxf = DxfWriter::new(&doc).write_to_vec().unwrap();
    let mut loaded = DxfReader::from_reader(Cursor::new(dxf)).unwrap().read().unwrap();
    assert_eq!(mtext_value(&loaded, host), "stale");
    let report = loaded.refresh_fields(&Context);
    assert_eq!(report.refreshed, vec![host]);
    assert_eq!(mtext_value(&loaded, host), format!("{:.2}", 4.0 * PI));
}

#[test]
fn length_and_radius_fields_refresh() {
    let mut doc = CadDocument::new();
    let line = doc
        .add_entity(EntityType::Line(Line::from_points(
            Vector3::ZERO,
            Vector3::new(3.0, 4.0, 0.0),
        )))
        .unwrap();
    let circle = doc
        .add_entity(EntityType::Circle(Circle::from_center_radius(
            Vector3::ZERO,
            3.0,
        )))
        .unwrap();
    let length_host = host_with_field(
        &mut doc,
        "\\AcObjProp Object(%<\\_ObjIdx 0>%).Length \\f \"%lu2%pr2\"",
        "0",
        vec![line],
    );
    let radius_host = host_with_field(
        &mut doc,
        "\\AcObjProp Object(%<\\_ObjIdx 0>%).Radius \\f \"%lu2%pr2\"",
        "0",
        vec![circle],
    );
    let report = doc.refresh_fields(&Context);
    assert_eq!(report.refreshed.len(), 2);
    assert_eq!(mtext_value(&doc, length_host), "5.00");
    assert_eq!(mtext_value(&doc, radius_host), "3.00");
}

#[test]
fn attribute_inside_insert_refreshes() {
    let mut doc = CadDocument::new();
    let circle = doc
        .add_entity(EntityType::Circle(Circle::from_center_radius(
            Vector3::ZERO,
            1.0,
        )))
        .unwrap();
    let mut attribute = AttributeEntity::new("AREA".into(), "stale".into());
    attribute.common.handle = doc.allocate_handle();
    let attribute_handle = attribute.common.handle;
    let mut insert = Insert::new("TITLE", Vector3::ZERO);
    insert.attributes.push(attribute);
    doc.add_entity(EntityType::Insert(insert)).unwrap();
    let mut field = NewField::new(AREA_CODE, "stale");
    field.objects = vec![circle];
    doc.set_text_field(attribute_handle, "%<\\_FldIdx 0>%", vec![field])
        .unwrap();

    let report = doc.refresh_fields(&Context);
    assert_eq!(report.refreshed, vec![attribute_handle]);
    let value = doc.entities().find_map(|e| match e {
        EntityType::Insert(i) => i.attributes.first().map(|a| a.value.clone()),
        _ => None,
    });
    assert_eq!(value.as_deref(), Some(format!("{:.2}", PI).as_str()));
}

#[test]
fn text_and_attdef_hosts_refresh() {
    let mut doc = CadDocument::new();
    let circle = doc
        .add_entity(EntityType::Circle(Circle::from_center_radius(
            Vector3::ZERO,
            1.0,
        )))
        .unwrap();
    let mut text = Text::with_value("stale", Vector3::ZERO);
    text.common.owner_handle = doc.header.model_space_block_handle;
    let text_host = doc.add_entity(EntityType::Text(text)).unwrap();
    let mut field = NewField::new(AREA_CODE, "stale");
    field.objects = vec![circle];
    doc.set_text_field(text_host, "%<\\_FldIdx 0>%", vec![field.clone()])
        .unwrap();

    let mut attdef = AttributeDefinition::simple("AREA");
    attdef.default_value = "stale".into();
    let attdef_host = doc
        .add_entity(EntityType::AttributeDefinition(attdef))
        .unwrap();
    doc.set_text_field(attdef_host, "%<\\_FldIdx 0>%", vec![field])
        .unwrap();

    let report = doc.refresh_fields(&Context);
    assert_eq!(report.refreshed.len(), 2);
    match doc.get_entity(text_host).unwrap() {
        EntityType::Text(t) => assert_eq!(t.value, format!("{:.2}", PI)),
        _ => panic!("expected TEXT"),
    }
    match doc.get_entity(attdef_host).unwrap() {
        EntityType::AttributeDefinition(a) => {
            assert_eq!(a.default_value, format!("{:.2}", PI))
        }
        _ => panic!("expected ATTDEF"),
    }
}

#[test]
fn custom_property_field_refreshes() {
    let mut doc = CadDocument::new();
    doc.summary_info
        .custom_properties
        .push(("Mine".into(), "42".into()));
    let host = host_with_field(&mut doc, "\\AcVar CustomDP.Mine", "old", Vec::new());
    let report = doc.refresh_fields(&Context);
    assert_eq!(report.refreshed, vec![host]);
    assert_eq!(mtext_value(&doc, host), "42");
}

#[test]
fn missing_object_keeps_cached_text() {
    let mut doc = CadDocument::new();
    let host = host_with_field(&mut doc, AREA_CODE, "stale", vec![Handle::new(0xFFFF)]);
    let report = doc.refresh_fields(&Context);
    assert!(report.refreshed.is_empty());
    assert_eq!(report.kept, vec![host]);
    assert_eq!(mtext_value(&doc, host), "stale");
}

#[test]
fn template_prefix_and_suffix_are_preserved() {
    let mut doc = CadDocument::new();
    let circle = doc
        .add_entity(EntityType::Circle(Circle::from_center_radius(
            Vector3::ZERO,
            2.0,
        )))
        .unwrap();
    let mut mtext = MText::new();
    mtext.common.owner_handle = doc.header.model_space_block_handle;
    let host = doc.add_entity(EntityType::MText(Box::new(mtext))).unwrap();
    let mut field = NewField::new(AREA_CODE, "stale");
    field.objects = vec![circle];
    doc.set_text_field(host, "A=%<\\_FldIdx 0>% m2", vec![field])
        .unwrap();
    doc.refresh_fields(&Context);
    assert_eq!(mtext_value(&doc, host), format!("A={:.2} m2", 4.0 * PI));
}

#[test]
fn no_fields_is_a_noop() {
    let mut doc = CadDocument::new();
    doc.add_entity(EntityType::Circle(Circle::from_center_radius(
        Vector3::ZERO,
        1.0,
    )))
    .unwrap();
    let report = doc.refresh_fields(&Context);
    assert!(report.refreshed.is_empty());
    assert!(report.kept.is_empty());
}

// ── dxf2json --eval-fields integration ───────────────────────────

/// The exported "text" property of the first text feature in a layer file.
fn exported_text(dir: &std::path::Path, layer: &str) -> String {
    let raw = std::fs::read_to_string(dir.join(format!("{layer}.json"))).unwrap();
    let json: serde_json::Value = serde_json::from_str(&raw).unwrap();
    json["features"]
        .as_array()
        .unwrap()
        .iter()
        .find_map(|f| f["properties"]["text"].as_str())
        .unwrap()
        .to_string()
}

#[test]
fn cli_eval_fields_refreshes_exported_text() {
    let (doc, host, _circle) = area_fixture();
    assert_eq!(mtext_value(&doc, host), "stale");
    let dir = std::env::temp_dir().join(format!("p04_field_refresh_{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let input = dir.join("fields.dxf");
    std::fs::write(&input, DxfWriter::new(&doc).write_to_vec().unwrap()).unwrap();

    let bin = env!("CARGO_BIN_EXE_dxf2json");
    let plain = dir.join("plain");
    let evaluated = dir.join("evaluated");
    for (out, extra) in [(&plain, &[][..]), (&evaluated, &["--eval-fields"][..])] {
        let status = std::process::Command::new(bin)
            .args(["-i", input.to_str().unwrap(), "-o", out.to_str().unwrap(), "-q"])
            .args(extra)
            .status()
            .unwrap();
        assert!(status.success());
    }
    // The MTEXT lands on layer "0" by default.
    assert_eq!(exported_text(&plain, "0"), "stale");
    assert_eq!(exported_text(&evaluated, "0"), format!("{:.2}", 4.0 * PI));
    std::fs::remove_dir_all(&dir).ok();
}