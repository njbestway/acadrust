//! A complex LTYPE survives a DWG save with its segments intact.
//!
//! The dash array is written once: a first pass resolves the text-area offsets
//! and the element flags, a second pass emits length / shape number / offsets /
//! scale / rotation / flags. Emitting the fields in both passes doubles every
//! segment, the reader then consumes the next segment's bits as this one's
//! flags, and the record ends in "Truncated DWG stream" (type_code=57) — which
//! is what a save of a drawing whose linetypes are re-encoded hit.

use std::io::Cursor;

use acadrust::tables::linetype::LineTypeComplexContent;
use acadrust::tables::{
    LineType, LineTypeComplexData, LineTypeElement, TextStyle,
};
use acadrust::types::{DxfVersion, Handle};
use acadrust::{CadDocument, DwgReader, DwgWriter};

const VERSIONS: [DxfVersion; 6] = [
    DxfVersion::AC1015,
    DxfVersion::AC1018,
    DxfVersion::AC1021,
    DxfVersion::AC1024,
    DxfVersion::AC1027,
    DxfVersion::AC1032,
];

/// A text style for the embedded string and an unnamed shape-file style for
/// the embedded glyph, plus a linetype that uses both between plain spaces.
fn document_with_complex_linetype(version: DxfVersion) -> (CadDocument, Handle, Handle) {
    let mut document = CadDocument::with_version(version);

    let mut text_style = TextStyle::new("GASTEXT");
    text_style.font_file = "txt.shx".into();
    text_style.handle = document.allocate_handle();
    let text_handle = text_style.handle;
    document.text_styles.add_allow_duplicate(text_style);

    let mut shape_style = TextStyle::new("");
    shape_style.font_file = "ltypeshp.shx".into();
    shape_style.handle = document.allocate_handle();
    let shape_handle = shape_style.handle;
    document.text_styles.add_allow_duplicate(shape_style);

    let mut linetype = LineType::new("GASLINE");
    linetype.handle = document.allocate_handle();
    linetype.description = "Gas line ----GAS----".into();

    let mut text = LineTypeElement::dash(0.5);
    text.complex = Some(LineTypeComplexData {
        content: LineTypeComplexContent::Text { text: "GAS".into() },
        style_handle: text_handle,
        scale: 0.2,
        rotation: 0.1,
        upright: true,
        offset: [0.05, -0.02],
        ..LineTypeComplexData::default()
    });
    let mut shape = LineTypeElement::dash(0.0);
    shape.complex = Some(LineTypeComplexData {
        content: LineTypeComplexContent::Shape { shape_number: 131 },
        style_handle: shape_handle,
        scale: 0.3,
        rotation: 0.0,
        absolute_rotation: true,
        offset: [0.0, 0.0],
        ..LineTypeComplexData::default()
    });
    linetype.elements.push(text);
    linetype.elements.push(LineTypeElement::space(0.25));
    linetype.elements.push(shape);
    linetype.elements.push(LineTypeElement::space(0.25));
    linetype.pattern_length = 1.0;
    document.line_types.add(linetype).unwrap();

    (document, text_handle, shape_handle)
}

#[test]
fn complex_linetype_segments_round_trip() {
    for version in VERSIONS {
        let (document, text_handle, shape_handle) =
            document_with_complex_linetype(version);
        let source = document.line_types.get("GASLINE").unwrap().clone();
        let bytes = DwgWriter::write_to_vec(&document).unwrap();
        let loaded = DwgReader::from_stream(Cursor::new(bytes)).read().unwrap();

        assert_eq!(
            loaded.notifications.error_count(),
            0,
            "{version:?}: re-encoded LTYPE records did not read back: {:?}",
            loaded.notifications
        );

        let restored = loaded
            .line_types
            .get("GASLINE")
            .unwrap_or_else(|| panic!("{version:?}: GASLINE is missing"));
        assert_eq!(restored.elements.len(), source.elements.len(), "{version:?}");
        assert_eq!(restored.pattern_length, source.pattern_length, "{version:?}");
        assert_eq!(restored.description, source.description, "{version:?}");

        for (index, (want, got)) in source
            .elements
            .iter()
            .zip(restored.elements.iter())
            .enumerate()
        {
            assert_eq!(got.length, want.length, "{version:?}: segment {index} length");
            match (&want.complex, &got.complex) {
                (None, None) => {}
                (Some(w), Some(g)) => {
                    assert_eq!(g.content, w.content, "{version:?}: segment {index} content");
                    assert_eq!(
                        g.style_handle, w.style_handle,
                        "{version:?}: segment {index} style handle"
                    );
                    assert_eq!(g.scale, w.scale, "{version:?}: segment {index} scale");
                    assert_eq!(g.rotation, w.rotation, "{version:?}: segment {index} rotation");
                    assert_eq!(g.offset, w.offset, "{version:?}: segment {index} offset");
                    assert_eq!(
                        g.is_absolute_rotation(),
                        w.is_absolute_rotation(),
                        "{version:?}: segment {index} absolute rotation"
                    );
                    assert_eq!(
                        g.is_upright(),
                        w.is_upright(),
                        "{version:?}: segment {index} upright"
                    );
                }
                (w, g) => panic!(
                    "{version:?}: segment {index} complex data {w:?} -> {g:?}"
                ),
            }
        }

        // The style handles the segments point at still name the same records.
        assert_eq!(
            loaded
                .text_styles
                .iter()
                .find(|s| s.handle == text_handle)
                .map(|s| s.name.clone()),
            Some("GASTEXT".to_string()),
            "{version:?}"
        );
        assert!(
            loaded
                .text_styles
                .iter()
                .any(|s| s.handle == shape_handle),
            "{version:?}: the shape-file STYLE is missing"
        );
        let _ = (text_handle, shape_handle);
    }
}