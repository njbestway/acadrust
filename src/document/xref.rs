//! External-reference (XREF) resolution and binding — audit report P0-1.
//!
//! [`CadDocument::resolve_xrefs`] loads every attached external reference
//! through a host-supplied [`XrefResolver`] and merges its model-space
//! geometry into the referencing block record, so downstream consumers
//! (GeoJSON export, render, explode) see a self-contained drawing.
//!
//! Two naming modes mirror AutoCAD's *Bind* and *Insert* commands
//! ([`NestedCopyMode`]):
//!
//! * **Bind** (default): dependent symbols become `XREF$0$SYMBOL`
//!   (collision-avoiding index), keeping the host's edited appearance when a
//!   `XREF|SYMBOL` placeholder already exists.
//! * **Insert**: dependent symbols merge into the host's plain `SYMBOL`
//!   names; existing host definitions win.
//!
//! The library stays IO-free: the resolver supplies already-loaded
//! [`CadDocument`]s (from file bytes, a cache, an archive, …). Nested xrefs
//! are resolved recursively with cycle detection and a depth limit.
//!
//! XCLIP boundaries ([`SpatialFilter`]) are honoured by replacing each
//! clipped INSERT's block with an anonymous copy whose geometry is clipped
//! to the boundary in block-definition space. Curves that cross the boundary
//! are discretised (counted as `clip_fallbacks`); entity types without a
//! planar clipper are retained unchanged (counted as `clip_retained`).
//! Clipping is planar (XY, normal ≈ +Z); non-planar geometry is retained.
//!
//! Limitations (v1): overlay xrefs propagate nested references like attached
//! ones; front/back clip planes are ignored; DimStyle arrow-block handles and
//! complex linetype shape files are not re-hosted.

use std::collections::{HashMap, HashSet};

use crate::entities::{
    Arc, AttributeEntity, Block, BlockEnd, Insert, LwPolyline, LwVertex, PolylineFlags, Text,
    Vertex2D,
};
use crate::nested_copy::NestedCopyMode;
use crate::objects::{ObjectType, SpatialFilter};
use crate::tables::{AppId, BlockRecord, DimStyle, Layer, LineType, Table, TableEntry, TextStyle};
use crate::types::{Handle, Vector2, Vector3};
use crate::{CadDocument, EntityType};

/// Host-supplied loader for external references.
///
/// `xref_path` is the raw path stored in the block record (may be relative,
/// absolute, or use Windows separators). `parent` is the referencing document
/// (its [`CadDocument::source_path`] can anchor relative resolution).
/// Return `None` when the reference cannot be provided; it is then reported
/// as [`XrefSkipReason::Unresolved`] and left untouched.
pub trait XrefResolver {
    fn resolve(&mut self, xref_path: &str, parent: &CadDocument) -> Option<CadDocument>;
}

impl<F> XrefResolver for F
where
    F: FnMut(&str, &CadDocument) -> Option<CadDocument>,
{
    fn resolve(&mut self, xref_path: &str, parent: &CadDocument) -> Option<CadDocument> {
        self(xref_path, parent)
    }
}

/// Options for [`CadDocument::resolve_xrefs_with`].
#[derive(Clone, Debug)]
pub struct XrefResolveOptions {
    /// Symbol naming mode (Bind = `XREF$0$SYM`, Insert = plain `SYM`).
    pub mode: NestedCopyMode,
    /// Maximum nesting depth for recursive resolution.
    pub max_depth: u32,
    /// Apply XCLIP boundaries to referencing INSERTs.
    pub clip: bool,
}

impl Default for XrefResolveOptions {
    fn default() -> Self {
        Self {
            mode: NestedCopyMode::Bind,
            max_depth: 32,
            clip: true,
        }
    }
}

/// Why an external reference was left unresolved.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum XrefSkipReason {
    /// The resolver could not provide the referenced drawing.
    Unresolved,
    /// The block record is marked unloaded (`is_xref_unloaded`).
    Unloaded,
    /// The reference chain revisits a file already being resolved.
    Cycle,
    /// [`XrefResolveOptions::max_depth`] was reached.
    DepthLimit,
}

/// One successfully resolved external reference.
#[derive(Clone, Debug)]
pub struct XrefResolved {
    /// Block record name of the xref in the host document.
    pub block_name: String,
    /// Raw `xref_path` that was resolved.
    pub path: String,
    /// Entities added to the host (model-space geometry, attributes, markers).
    pub entities_added: usize,
    /// Child block definitions merged into the host.
    pub blocks_merged: usize,
    /// INSERTs redirected to a clipped anonymous block copy.
    pub clipped_inserts: usize,
    /// Curves discretised because they cross the clip boundary.
    pub clip_fallbacks: usize,
    /// Entities retained unchanged because no planar clipper applies.
    pub clip_retained: usize,
}

/// One external reference that was skipped.
#[derive(Clone, Debug)]
pub struct XrefSkipped {
    pub block_name: String,
    pub path: String,
    pub reason: XrefSkipReason,
}

/// Outcome of a [`CadDocument::resolve_xrefs`] run.
#[derive(Clone, Debug, Default)]
pub struct XrefResolveReport {
    pub resolved: Vec<XrefResolved>,
    pub skipped: Vec<XrefSkipped>,
}

impl XrefResolveReport {
    /// Total entities added across all resolved references.
    pub fn entities_added(&self) -> usize {
        self.resolved.iter().map(|r| r.entities_added).sum()
    }
}

impl CadDocument {
    /// Resolve all attached external references with default options
    /// (Bind naming, XCLIP applied). See [`resolve_xrefs_with`](Self::resolve_xrefs_with).
    pub fn resolve_xrefs(&mut self, resolver: &mut dyn XrefResolver) -> XrefResolveReport {
        self.resolve_xrefs_with(resolver, &XrefResolveOptions::default())
    }

    /// Resolve all attached external references into this document.
    ///
    /// Each block record flagged `is_xref`/`is_xref_overlay` with a non-empty
    /// `xref_path` is loaded through `resolver`, its own xrefs are resolved
    /// recursively, and its model-space geometry is merged into the block
    /// record (which loses its xref status). Referencing INSERTs keep their
    /// identity and transform; with `options.clip`, INSERTs carrying an
    /// XCLIP boundary are redirected to a clipped anonymous block copy.
    pub fn resolve_xrefs_with(
        &mut self,
        resolver: &mut dyn XrefResolver,
        options: &XrefResolveOptions,
    ) -> XrefResolveReport {
        let mut report = XrefResolveReport::default();
        let mut cache: HashMap<String, CadDocument> = HashMap::new();
        let mut failed: HashSet<String> = HashSet::new();
        let mut chain: Vec<String> = Vec::new();
        resolve_xrefs_inner(
            self,
            resolver,
            options,
            &mut cache,
            &mut failed,
            &mut chain,
            &mut report,
        );
        report
    }
}

fn path_key(path: &str) -> String {
    path.replace('\\', "/").to_lowercase()
}

fn resolve_xrefs_inner(
    doc: &mut CadDocument,
    resolver: &mut dyn XrefResolver,
    options: &XrefResolveOptions,
    cache: &mut HashMap<String, CadDocument>,
    failed: &mut HashSet<String>,
    chain: &mut Vec<String>,
    report: &mut XrefResolveReport,
) {
    let xrefs: Vec<(String, String, bool)> = doc
        .block_records
        .iter()
        .filter(|br| {
            (br.flags.is_xref || br.flags.is_xref_overlay) && !br.xref_path.is_empty()
        })
        .map(|br| (br.name.clone(), br.xref_path.clone(), br.flags.is_xref_unloaded))
        .collect();
    for (name, path, unloaded) in xrefs {
        if unloaded {
            report.skipped.push(XrefSkipped {
                block_name: name,
                path,
                reason: XrefSkipReason::Unloaded,
            });
            continue;
        }
        let key = path_key(&path);
        if chain.contains(&key) {
            report.skipped.push(XrefSkipped {
                block_name: name,
                path,
                reason: XrefSkipReason::Cycle,
            });
            continue;
        }
        if chain.len() as u32 >= options.max_depth {
            report.skipped.push(XrefSkipped {
                block_name: name,
                path,
                reason: XrefSkipReason::DepthLimit,
            });
            continue;
        }
        let mut child = if let Some(cached) = cache.remove(&key) {
            cached
        } else if failed.contains(&key) {
            report.skipped.push(XrefSkipped {
                block_name: name,
                path,
                reason: XrefSkipReason::Unresolved,
            });
            continue;
        } else {
            match resolver.resolve(&path, doc) {
                Some(child) => child,
                None => {
                    failed.insert(key);
                    report.skipped.push(XrefSkipped {
                        block_name: name,
                        path,
                        reason: XrefSkipReason::Unresolved,
                    });
                    continue;
                }
            }
        };
        chain.push(key.clone());
        resolve_xrefs_inner(&mut child, resolver, options, cache, failed, chain, report);
        chain.pop();
        let resolved = merge_xref_child(doc, &mut child, &name, &path, options);
        cache.insert(key, child);
        report.resolved.push(resolved);
    }
}

// ═══════════════════════════════════════════════════════════════
//  Symbol-table merge (layers / linetypes / styles / app ids)
// ═══════════════════════════════════════════════════════════════

/// Name and handle remapping produced by merging one child symbol table.
#[derive(Default)]
struct SymbolMap {
    /// Child source name (upper-case) → destination name in the host.
    by_source: HashMap<String, String>,
    /// Host placeholder `XREF|SYM` (upper-case) → destination name.
    parent_renames: HashMap<String, String>,
    /// Child entry handle → host entry handle.
    handles: HashMap<Handle, Handle>,
}

impl SymbolMap {
    fn lookup(&self, name: &str) -> Option<String> {
        self.by_source.get(&name.to_ascii_uppercase()).cloned()
    }

    fn parent_lookup(&self, name: &str) -> Option<String> {
        self.parent_renames.get(&name.to_ascii_uppercase()).cloned()
    }
}

#[derive(Default)]
struct SymbolMaps {
    layers: SymbolMap,
    line_types: SymbolMap,
    text_styles: SymbolMap,
    dim_styles: SymbolMap,
    app_ids: SymbolMap,
}

fn is_standard_symbol(name: &str) -> bool {
    matches!(
        name.to_ascii_uppercase().as_str(),
        "0" | "BYLAYER" | "BYBLOCK" | "CONTINUOUS" | "STANDARD"
    )
}

enum SymbolAction<T> {
    /// Destination already exists in the host: reuse it.
    Reuse {
        source: String,
        dest: String,
        child_handle: Handle,
        dest_handle: Handle,
        placeholder: Option<(String, Handle)>,
    },
    /// Host holds a `XREF|SYM` placeholder: rename it, keeping its handle
    /// and edited appearance.
    Rename {
        source: String,
        dest: String,
        placeholder: String,
        placeholder_handle: Handle,
        child_handle: Handle,
    },
    /// Import a sanitized clone of the child entry under a fresh handle.
    Import {
        source: String,
        entry: T,
        child_handle: Handle,
    },
}

fn unique_name(mut candidate: String, exists: impl Fn(&str) -> bool) -> String {
    if !exists(&candidate) {
        return candidate;
    }
    // `X$0$SYM` → `X$1$SYM`, …
    if let Some((prefix, rest)) = candidate.split_once("$0$") {
        let mut index = 1usize;
        loop {
            let next = format!("{prefix}${index}${rest}");
            if !exists(&next) {
                return next;
            }
            index += 1;
        }
    }
    let base = candidate.clone();
    let mut index = 1usize;
    loop {
        candidate = format!("{base}_{index}");
        if !exists(&candidate) {
            return candidate;
        }
        index += 1;
    }
}

/// Two-phase merge of one child symbol table into the host.
fn merge_symbol_table<T: TableEntry + Clone>(
    doc: &mut CadDocument,
    child: &CadDocument,
    select: fn(&CadDocument) -> &Table<T>,
    select_mut: fn(&mut CadDocument) -> &mut Table<T>,
    xref_name: &str,
    mode: NestedCopyMode,
    sanitize: fn(&mut T),
) -> SymbolMap {
    let mut actions: Vec<SymbolAction<T>> = Vec::new();
    let mut planned: HashSet<String> = HashSet::new();
    for entry in select(child).iter() {
        let source = entry.name().to_string();
        let child_handle = entry.handle();
        if is_standard_symbol(&source) {
            if let Some(existing) = select(doc).get(&source) {
                actions.push(SymbolAction::Reuse {
                    source,
                    dest: existing.name().to_string(),
                    child_handle,
                    dest_handle: existing.handle(),
                    placeholder: None,
                });
            } else {
                let mut imported = entry.clone();
                sanitize(&mut imported);
                actions.push(SymbolAction::Import {
                    source,
                    entry: imported,
                    child_handle,
                });
            }
            continue;
        }
        let local = match mode {
            NestedCopyMode::Insert => source
                .rsplit('|')
                .next()
                .unwrap_or(&source)
                .to_string(),
            NestedCopyMode::Bind => source.replace('|', "$0$"),
        };
        let placeholder = format!("{xref_name}|{source}");
        let ph = select(doc)
            .get(&placeholder)
            .map(|p| (p.name().to_string(), p.handle()));
        if mode == NestedCopyMode::Insert && select(doc).contains(&local) {
            let existing = select(doc).get(&local).expect("contains checked");
            actions.push(SymbolAction::Reuse {
                source,
                dest: existing.name().to_string(),
                child_handle,
                dest_handle: existing.handle(),
                placeholder: ph,
            });
            continue;
        }
        let base_dest = match mode {
            NestedCopyMode::Insert => local.clone(),
            NestedCopyMode::Bind => format!("{xref_name}$0${local}"),
        };
        let dest = unique_name(base_dest, |name| {
            select(doc).contains(name) || planned.contains(&name.to_ascii_uppercase())
        });
        planned.insert(dest.to_ascii_uppercase());
        if let Some((ph_name, ph_handle)) = ph {
            actions.push(SymbolAction::Rename {
                source,
                dest,
                placeholder: ph_name,
                placeholder_handle: ph_handle,
                child_handle,
            });
        } else {
            let mut imported = entry.clone();
            imported.set_name(dest.clone());
            sanitize(&mut imported);
            actions.push(SymbolAction::Import {
                source,
                entry: imported,
                child_handle,
            });
        }
    }
    let mut map = SymbolMap::default();
    for action in actions {
        match action {
            SymbolAction::Reuse {
                source,
                dest,
                child_handle,
                dest_handle,
                placeholder,
            } => {
                map.by_source
                    .insert(source.to_ascii_uppercase(), dest.clone());
                map.handles.insert(child_handle, dest_handle);
                if let Some((ph, ph_handle)) = placeholder {
                    map.parent_renames
                        .insert(ph.to_ascii_uppercase(), dest.clone());
                    map.handles.insert(ph_handle, dest_handle);
                    select_mut(doc).remove(&ph);
                }
            }
            SymbolAction::Rename {
                source,
                dest,
                placeholder,
                placeholder_handle,
                child_handle,
            } => {
                let _ = select_mut(doc).rename(&placeholder, dest.clone());
                if let Some(entry) = select_mut(doc).get_mut(&dest) {
                    sanitize(entry);
                }
                map.by_source
                    .insert(source.to_ascii_uppercase(), dest.clone());
                map.parent_renames
                    .insert(placeholder.to_ascii_uppercase(), dest);
                map.handles.insert(child_handle, placeholder_handle);
            }
            SymbolAction::Import {
                source,
                mut entry,
                child_handle,
            } => {
                let handle = doc.allocate_handle();
                entry.set_handle(handle);
                let dest = entry.name().to_string();
                select_mut(doc).add_or_replace(entry);
                map.by_source.insert(source.to_ascii_uppercase(), dest);
                map.handles.insert(child_handle, handle);
            }
        }
    }
    map
}

fn sanitize_layer(layer: &mut Layer) {
    layer.flags.xref_dependent = false;
    layer.xref_block_record_handle = Handle::NULL;
    layer.material = Handle::NULL;
    layer.plotstyle_handle = Handle::NULL;
}

fn sanitize_line_type(line: &mut LineType) {
    line.xref_dependent = false;
    line.xref_block_record_handle = Handle::NULL;
}

fn sanitize_text_style(style: &mut TextStyle) {
    style.xref_dependent = false;
    style.xref_block_record_handle = Handle::NULL;
}

fn sanitize_dim_style(style: &mut DimStyle) {
    style.xref_dependent = false;
    style.xref_handle = Handle::NULL;
    style.xref_reference = false;
}

fn sanitize_app_id(_: &mut AppId) {}

fn merge_symbols(
    doc: &mut CadDocument,
    child: &CadDocument,
    xref_name: &str,
    mode: NestedCopyMode,
) -> SymbolMaps {
    let app_ids = merge_symbol_table(
        doc,
        child,
        |d| &d.app_ids,
        |d| &mut d.app_ids,
        xref_name,
        mode,
        sanitize_app_id,
    );
    let text_styles = merge_symbol_table(
        doc,
        child,
        |d| &d.text_styles,
        |d| &mut d.text_styles,
        xref_name,
        mode,
        sanitize_text_style,
    );
    let dim_styles = merge_symbol_table(
        doc,
        child,
        |d| &d.dim_styles,
        |d| &mut d.dim_styles,
        xref_name,
        mode,
        sanitize_dim_style,
    );
    let line_types = merge_symbol_table(
        doc,
        child,
        |d| &d.line_types,
        |d| &mut d.line_types,
        xref_name,
        mode,
        sanitize_line_type,
    );
    let layers = merge_symbol_table(
        doc,
        child,
        |d| &d.layers,
        |d| &mut d.layers,
        xref_name,
        mode,
        sanitize_layer,
    );
    // Post-passes: re-host references carried inside the merged entries.
    let mut layer_dests: Vec<String> = layers.by_source.values().cloned().collect();
    layer_dests.sort();
    layer_dests.dedup();
    for dest in layer_dests {
        if let Some(layer) = doc.layers.get_mut(&dest) {
            // A renamed host placeholder layer still carries `XREF|LT`
            // linetype names: fall back to the parent rename map so the
            // reference does not dangle after the placeholder is gone.
            if let Some(mapped) = line_types
                .lookup(&layer.line_type)
                .or_else(|| line_types.parent_lookup(&layer.line_type))
            {
                layer.line_type = mapped;
            }
        }
    }
    let mut line_dests: Vec<String> = line_types.by_source.values().cloned().collect();
    line_dests.sort();
    line_dests.dedup();
    for dest in line_dests {
        if let Some(line) = doc.line_types.get_mut(&dest) {
            for element in &mut line.elements {
                if let Some(complex) = &mut element.complex {
                    if let Some(mapped) = text_styles.handles.get(&complex.style_handle) {
                        complex.style_handle = *mapped;
                    }
                }
            }
        }
    }
    SymbolMaps {
        layers,
        line_types,
        text_styles,
        dim_styles,
        app_ids,
    }
}

// ═══════════════════════════════════════════════════════════════
//  Block + geometry merge
// ═══════════════════════════════════════════════════════════════

struct MergeCtx<'a> {
    xref_name: &'a str,
    mode: NestedCopyMode,
    maps: SymbolMaps,
    /// Child block name (upper-case) → host block name.
    block_map: HashMap<String, String>,
    blocks_merged: usize,
    entities_added: usize,
}

fn merge_xref_child(
    parent: &mut CadDocument,
    child: &mut CadDocument,
    xref_name: &str,
    path: &str,
    options: &XrefResolveOptions,
) -> XrefResolved {
    let maps = merge_symbols(parent, child, xref_name, options.mode);
    let mut ctx = MergeCtx {
        xref_name,
        mode: options.mode,
        maps,
        block_map: HashMap::new(),
        blocks_merged: 0,
        entities_added: 0,
    };
    let xref_handle = parent
        .block_records
        .get(xref_name)
        .map(|br| br.handle)
        .unwrap_or(Handle::NULL);
    let ms_handle = child.header.model_space_block_handle;
    let base = child
        .block_records
        .get("*Model_Space")
        .map(|br| br.base_point)
        .unwrap_or(Vector3::ZERO);
    let offset = base * -1.0;
    let ms_entities: Vec<EntityType> = child
        .entities()
        .filter(|e| e.common().owner_handle == ms_handle)
        .cloned()
        .collect();
    for entity in ms_entities {
        merge_entity(&mut ctx, parent, child, entity, xref_handle, offset);
    }
    // The xref becomes an ordinary block definition.
    if let Some(br) = parent.block_records.get_mut(xref_name) {
        br.flags.is_xref = false;
        br.flags.is_xref_overlay = false;
        br.flags.is_external = false;
        br.flags.is_xref_unloaded = false;
        br.xref_path.clear();
        br.preview_data.clear();
        br.insert_count_bytes.clear();
    }
    remap_parent_placeholders(parent, &ctx.maps);
    let mut clipped_inserts = 0;
    let mut clip_fallbacks = 0;
    let mut clip_retained = 0;
    if options.clip {
        clip_xref_inserts(
            parent,
            xref_name,
            &mut clipped_inserts,
            &mut clip_fallbacks,
            &mut clip_retained,
        );
    }
    XrefResolved {
        block_name: xref_name.to_string(),
        path: path.to_string(),
        entities_added: ctx.entities_added,
        blocks_merged: ctx.blocks_merged,
        clipped_inserts,
        clip_fallbacks,
        clip_retained,
    }
}

/// Merge one child block definition into the host, returning its host name.
fn merge_block(
    ctx: &mut MergeCtx<'_>,
    parent: &mut CadDocument,
    child: &mut CadDocument,
    name: &str,
) -> String {
    let key = name.to_ascii_uppercase();
    if let Some(dest) = ctx.block_map.get(&key) {
        return dest.clone();
    }
    let Some(child_record) = child.block_records.get(name) else {
        return name.to_string();
    };
    if child_record.is_model_space() || child_record.is_paper_space() || child_record.is_layout() {
        return name.to_string();
    }
    let dest = if child_record.is_anonymous() {
        unique_anonymous_name(parent)
    } else {
        match ctx.mode {
            NestedCopyMode::Bind => unique_name(
                format!("{}$0${}", ctx.xref_name, name),
                |n| parent.block_records.contains(n),
            ),
            NestedCopyMode::Insert => {
                if parent.block_records.contains(name) {
                    // Host already defines this name: keep both geometries by
                    // falling back to bind-style naming instead of overwriting.
                    unique_name(
                        format!("{}$0${}", ctx.xref_name, name),
                        |n| parent.block_records.contains(n),
                    )
                } else {
                    name.to_string()
                }
            }
        }
    };
    // Insert before recursing so cyclic block graphs terminate.
    ctx.block_map.insert(key, dest.clone());
    let mut record = BlockRecord::new(&dest);
    record.handle = parent.allocate_handle();
    record.base_point = child_record.base_point;
    record.units = child_record.units;
    record.explodable = child_record.explodable;
    record.scale_uniformly = child_record.scale_uniformly;
    record.flags.anonymous = dest.starts_with('*');
    record.flags.has_attributes = child_record.flags.has_attributes;
    let br_handle = record.handle;
    parent.block_records.add_or_replace(record);
    let mut marker = Block::new(&dest, child_record.base_point);
    marker.common.owner_handle = br_handle;
    let marker_handle = parent
        .add_entity(EntityType::Block(marker))
        .unwrap_or(Handle::NULL);
    let mut end = BlockEnd::new();
    end.common.owner_handle = br_handle;
    let end_handle = parent
        .add_entity(EntityType::BlockEnd(end))
        .unwrap_or(Handle::NULL);
    if let Some(record) = parent.block_records.get_mut(&dest) {
        record.block_entity_handle = marker_handle;
        record.block_end_handle = end_handle;
    }
    let geometry: Vec<EntityType> = child
        .entities()
        .filter(|e| e.common().owner_handle == child_record.handle)
        .cloned()
        .collect();
    for entity in geometry {
        merge_entity(ctx, parent, child, entity, br_handle, Vector3::ZERO);
    }
    ctx.blocks_merged += 1;
    dest
}

fn unique_anonymous_name(parent: &CadDocument) -> String {
    let mut index = 1usize;
    loop {
        let name = format!("*X{index}");
        if !parent.block_records.contains(&name) {
            return name;
        }
        index += 1;
    }
}

/// Clone one child entity into the host under `owner`, applying `offset`.
fn merge_entity(
    ctx: &mut MergeCtx<'_>,
    parent: &mut CadDocument,
    child: &mut CadDocument,
    entity: EntityType,
    owner: Handle,
    offset: Vector3,
) {
    match &entity {
        EntityType::Insert(insert) => {
            let dest_block = merge_block(ctx, parent, child, &insert.block_name);
            let mut cloned = entity.clone();
            let inline_attribs = if let EntityType::Insert(insert) = &mut cloned {
                insert.block_name = dest_block;
                insert.seqend_handle = None;
                insert.view_rep_handle = None;
                std::mem::take(&mut insert.attributes)
            } else {
                Vec::new()
            };
            prepare_entity(parent, ctx, &mut cloned, owner, offset);
            let new_handle = parent.add_entity(cloned).ok();
            ctx.entities_added += 1;
            if let Some(insert_handle) = new_handle {
                if !inline_attribs.is_empty() {
                    // DWG model: ATTRIBs ride inline on the INSERT.
                    let mut rehosted = Vec::with_capacity(inline_attribs.len());
                    for attrib in inline_attribs {
                        let mut wrapped = EntityType::AttributeEntity(attrib);
                        prepare_entity(parent, ctx, &mut wrapped, insert_handle, offset);
                        if let EntityType::AttributeEntity(attrib) = &mut wrapped {
                            attrib.common.handle = parent.allocate_handle();
                            rehosted.push(attrib.clone());
                        }
                    }
                    if let Some(EntityType::Insert(insert)) =
                        parent.get_entity_mut(insert_handle)
                    {
                        insert.attributes = rehosted;
                    }
                } else {
                    // DXF-style documents: ATTRIBs are flat entities owned by
                    // the INSERT handle.
                    let attribs: Vec<EntityType> = child
                        .entities()
                        .filter(|e| {
                            matches!(e, EntityType::AttributeEntity(_))
                                && e.common().owner_handle == insert.common.handle
                        })
                        .cloned()
                        .collect();
                    for mut attrib in attribs {
                        prepare_entity(parent, ctx, &mut attrib, insert_handle, offset);
                        if parent.add_entity(attrib).is_ok() {
                            ctx.entities_added += 1;
                        }
                    }
                }
            }
        }
        EntityType::Dimension(dimension) => {
            let dest_block = merge_block(ctx, parent, child, &dimension.base().block_name);
            let mut cloned = entity.clone();
            if let EntityType::Dimension(dimension) = &mut cloned {
                dimension.base_mut().block_name = dest_block;
            }
            prepare_entity(parent, ctx, &mut cloned, owner, offset);
            if parent.add_entity(cloned).is_ok() {
                ctx.entities_added += 1;
            }
        }
        EntityType::MLine(_) | EntityType::MultiLeader(_) | EntityType::Table(_) => {
            // Style/object-graph heavy entities are reduced to primitives in
            // the child before merging (their objects are not re-hosted).
            let parts = child.explode_entity(&entity);
            for part in parts {
                merge_entity(ctx, parent, child, part, owner, offset);
            }
        }
        _ => {
            let mut cloned = entity.clone();
            prepare_entity(parent, ctx, &mut cloned, owner, offset);
            if parent.add_entity(cloned).is_ok() {
                ctx.entities_added += 1;
            }
        }
    }
}

/// Reset child-document identity/references and remap symbol names.
fn prepare_entity(
    parent: &CadDocument,
    ctx: &MergeCtx<'_>,
    entity: &mut EntityType,
    owner: Handle,
    offset: Vector3,
) {
    {
        let common = entity.common_mut();
        common.handle = Handle::NULL;
        common.owner_handle = owner;
        common.xdictionary_handle = None;
        common.reactors.clear();
        common.material_handle = None;
        common.material_flags = 0;
        common.plotstyle_handle = None;
        common.plotstyle_flags = 0;
        common.color_book_handle = None;
        common.full_visual_style_handle = None;
        common.face_visual_style_handle = None;
        common.edge_visual_style_handle = None;
        common.r12_metadata = None;
        common.graphic_data = None;
        common.entity_mode = None;
        common.raw_record = None;
        if let Some(name) = ctx.maps.layers.lookup(&common.layer) {
            common.layer = name;
        }
        common.layer_handle = parent.layers.get(&common.layer).map(|l| l.handle);
        if let Some(name) = ctx.maps.line_types.lookup(&common.linetype) {
            common.linetype = name;
        }
        common.linetype_handle = parent.line_types.get(&common.linetype).map(|l| l.handle);
        // Re-host XDATA application names; raw EED blobs key child app handles.
        common.extended_data.raw_dwg_eed.clear();
        for record in common.extended_data.records_mut() {
            if let Some(name) = ctx.maps.app_ids.lookup(&record.application_name) {
                record.application_name = name;
            }
        }
    }
    match entity {
        EntityType::Text(text) => {
            if let Some(name) = ctx.maps.text_styles.lookup(&text.style) {
                text.style = name;
            }
        }
        EntityType::MText(mtext) => {
            if let Some(name) = ctx.maps.text_styles.lookup(&mtext.style) {
                mtext.style = name;
            }
        }
        EntityType::AttributeEntity(attrib) => {
            if let Some(name) = ctx.maps.text_styles.lookup(&attrib.text_style) {
                attrib.text_style = name;
            }
        }
        EntityType::AttributeDefinition(attdef) => {
            if let Some(name) = ctx.maps.text_styles.lookup(&attdef.text_style) {
                attdef.text_style = name;
            }
        }
        EntityType::Shape(shape) => {
            if let Some(name) = ctx.maps.text_styles.lookup(&shape.style_name) {
                shape.style_name = name;
            }
            shape.style_handle = None;
        }
        EntityType::Leader(leader) => {
            if let Some(name) = ctx.maps.dim_styles.lookup(&leader.dimension_style) {
                leader.dimension_style = name;
            }
        }
        EntityType::Dimension(dimension) => {
            let base = dimension.base_mut();
            if let Some(name) = ctx.maps.dim_styles.lookup(&base.style_name) {
                base.style_name = name;
            }
        }
        _ => {}
    }
    if offset.x.abs() > 1e-15 || offset.y.abs() > 1e-15 || offset.z.abs() > 1e-15 {
        entity.as_entity_mut().translate(offset);
    }
}

/// Remap host entities that still reference `XREF|SYM` placeholders.
/// Only touched entities lose their verbatim DWG record.
fn remap_parent_placeholders(parent: &mut CadDocument, maps: &SymbolMaps) {
    let layer_handles: HashMap<String, Handle> = parent
        .layers
        .iter()
        .map(|l| (l.name.to_ascii_uppercase(), l.handle))
        .collect();
    let line_handles: HashMap<String, Handle> = parent
        .line_types
        .iter()
        .map(|l| (l.name.to_ascii_uppercase(), l.handle))
        .collect();
    let mut targets: Vec<Handle> = Vec::new();
    for entity in parent.entities() {
        let common = entity.common();
        let mut needs = maps.layers.parent_lookup(&common.layer).is_some()
            || maps.line_types.parent_lookup(&common.linetype).is_some();
        if !needs {
            needs = match entity {
                EntityType::Text(t) => maps.text_styles.parent_lookup(&t.style).is_some(),
                EntityType::MText(m) => maps.text_styles.parent_lookup(&m.style).is_some(),
                EntityType::AttributeEntity(a) => {
                    maps.text_styles.parent_lookup(&a.text_style).is_some()
                }
                EntityType::AttributeDefinition(a) => {
                    maps.text_styles.parent_lookup(&a.text_style).is_some()
                }
                EntityType::Shape(s) => maps.text_styles.parent_lookup(&s.style_name).is_some(),
                EntityType::Leader(l) => {
                    maps.dim_styles.parent_lookup(&l.dimension_style).is_some()
                }
                EntityType::Dimension(d) => {
                    maps.dim_styles.parent_lookup(&d.base().style_name).is_some()
                }
                _ => false,
            };
        }
        if needs {
            targets.push(common.handle);
        }
    }
    for handle in targets {
        let Some(entity) = parent.get_entity_mut(handle) else {
            continue;
        };
        {
            let common = entity.common_mut();
            if let Some(name) = maps.layers.parent_lookup(&common.layer) {
                common.layer = name;
            }
            common.layer_handle = layer_handles
                .get(&common.layer.to_ascii_uppercase())
                .copied();
            if let Some(name) = maps.line_types.parent_lookup(&common.linetype) {
                common.linetype = name;
            }
            common.linetype_handle = line_handles
                .get(&common.linetype.to_ascii_uppercase())
                .copied();
        }
        match entity {
            EntityType::Text(t) => {
                if let Some(name) = maps.text_styles.parent_lookup(&t.style) {
                    t.style = name;
                }
            }
            EntityType::MText(m) => {
                if let Some(name) = maps.text_styles.parent_lookup(&m.style) {
                    m.style = name;
                }
            }
            EntityType::AttributeEntity(a) => {
                if let Some(name) = maps.text_styles.parent_lookup(&a.text_style) {
                    a.text_style = name;
                }
            }
            EntityType::AttributeDefinition(a) => {
                if let Some(name) = maps.text_styles.parent_lookup(&a.text_style) {
                    a.text_style = name;
                }
            }
            EntityType::Shape(s) => {
                if let Some(name) = maps.text_styles.parent_lookup(&s.style_name) {
                    s.style_name = name;
                }
            }
            EntityType::Leader(l) => {
                if let Some(name) = maps.dim_styles.parent_lookup(&l.dimension_style) {
                    l.dimension_style = name;
                }
            }
            EntityType::Dimension(d) => {
                let base = d.base_mut();
                if let Some(name) = maps.dim_styles.parent_lookup(&base.style_name) {
                    base.style_name = name;
                }
            }
            _ => {}
        }
    }
}

// ═══════════════════════════════════════════════════════════════
//  XCLIP: clipped anonymous block copies
// ═══════════════════════════════════════════════════════════════

fn clip_xref_inserts(
    parent: &mut CadDocument,
    xref_name: &str,
    clipped: &mut usize,
    fallbacks: &mut usize,
    retained: &mut usize,
) {
    let mut jobs: Vec<(Handle, Vec<Vector2>)> = Vec::new();
    for entity in parent.entities() {
        if let EntityType::Insert(insert) = entity {
            if insert.block_name.eq_ignore_ascii_case(xref_name) {
                if let Some(polygon) = clip_polygon_block_space(parent, insert) {
                    jobs.push((insert.common.handle, polygon));
                }
            }
        }
    }
    for (handle, polygon) in jobs {
        if let Some(copy) = clipped_block_copy(parent, xref_name, &polygon, fallbacks, retained) {
            if let Some(EntityType::Insert(insert)) = parent.get_entity_mut(handle) {
                insert.block_name = copy;
                *clipped += 1;
            }
        }
    }
}

/// INSERT.xdictionary → ACAD_FILTER → SPATIAL (same chain as the renderer).
fn spatial_filter<'a>(doc: &'a CadDocument, insert: &Insert) -> Option<&'a SpatialFilter> {
    let dictionary = insert.common.xdictionary_handle?;
    let ObjectType::Dictionary(dictionary) = doc.objects.get(&dictionary)? else {
        return None;
    };
    let filter_dictionary = dictionary
        .entries
        .iter()
        .find(|(name, _)| name.eq_ignore_ascii_case("ACAD_FILTER"))
        .map(|(_, handle)| *handle)?;
    let ObjectType::Dictionary(filter_dictionary) = doc.objects.get(&filter_dictionary)? else {
        return None;
    };
    let spatial = filter_dictionary
        .entries
        .iter()
        .find(|(name, _)| name.eq_ignore_ascii_case("SPATIAL"))
        .map(|(_, handle)| *handle)?;
    match doc.objects.get(&spatial)? {
        ObjectType::SpatialFilter(filter) => Some(filter),
        _ => None,
    }
}

/// Clip boundary mapped into block-definition space: boundary-local points
/// through `clip_bound_transform` (the INSERT transform is *not* applied —
/// clipping happens before the block reference places the geometry).
fn clip_polygon_block_space(doc: &CadDocument, insert: &Insert) -> Option<Vec<Vector2>> {
    let filter = spatial_filter(doc, insert)?;
    if !filter.display_enabled || filter.boundary_points.len() < 2 {
        return None;
    }
    let local = if filter.boundary_points.len() == 2 {
        rectangle_corners(filter.boundary_points[0], filter.boundary_points[1])
    } else {
        filter.boundary_points.clone()
    };
    Some(
        local
            .into_iter()
            .map(|point| {
                let placed = filter
                    .clip_bound_transform
                    .transform_point(Vector3::new(point.x, point.y, 0.0));
                Vector2::new(placed.x, placed.y)
            })
            .collect(),
    )
}

pub(crate) fn rectangle_corners(a: Vector2, b: Vector2) -> Vec<Vector2> {
    let min_x = a.x.min(b.x);
    let min_y = a.y.min(b.y);
    let max_x = a.x.max(b.x);
    let max_y = a.y.max(b.y);
    vec![
        Vector2::new(min_x, min_y),
        Vector2::new(max_x, min_y),
        Vector2::new(max_x, max_y),
        Vector2::new(min_x, max_y),
    ]
}

/// Build an anonymous block holding the clipped copy of `src_name`'s geometry.
fn clipped_block_copy(
    parent: &mut CadDocument,
    src_name: &str,
    polygon: &[Vector2],
    fallbacks: &mut usize,
    retained: &mut usize,
) -> Option<String> {
    let (src_handle, base) = {
        let record = parent.block_records.get(src_name)?;
        (record.handle, record.base_point)
    };
    let geometry: Vec<EntityType> = parent
        .entities()
        .filter(|e| e.common().owner_handle == src_handle)
        .cloned()
        .collect();
    if geometry.is_empty() {
        return None;
    }
    let name = unique_anonymous_name(parent);
    let mut record = BlockRecord::new(&name);
    record.handle = parent.allocate_handle();
    record.flags.anonymous = true;
    record.base_point = base;
    let br_handle = record.handle;
    parent.block_records.add_or_replace(record);
    let mut marker = Block::new(&name, base);
    marker.common.owner_handle = br_handle;
    let marker_handle = parent.add_entity(EntityType::Block(marker)).ok()?;
    let mut end = BlockEnd::new();
    end.common.owner_handle = br_handle;
    let end_handle = parent.add_entity(EntityType::BlockEnd(end)).ok()?;
    if let Some(record) = parent.block_records.get_mut(&name) {
        record.block_entity_handle = marker_handle;
        record.block_end_handle = end_handle;
    }
    for entity in geometry {
        // Nested references and dimensions are flattened first so every
        // primitive can be clipped in the same (block-definition) space.
        let parts: Vec<EntityType> =
            if matches!(&entity, EntityType::Insert(_) | EntityType::Dimension(_)) {
                let flattened: Vec<EntityType> = parent
                    .explode_entity(&entity)
                    .into_iter()
                    .map(|part| match part {
                        // ATTRIB is only legal under an INSERT; after
                        // flattening it becomes plain text.
                        EntityType::AttributeEntity(attrib) => {
                            EntityType::Text(attrib_to_text(attrib))
                        }
                        other => other,
                    })
                    .collect();
                if flattened.is_empty() {
                    // MINSERT, non-explodable and xref-flagged references
                    // explode to nothing; keep the original entity so
                    // clip_entity retains and counts it instead of silently
                    // dropping the geometry.
                    vec![entity]
                } else {
                    flattened
                }
            } else {
                vec![entity]
            };
        for part in parts {
            for mut piece in clip_entity(part, polygon, fallbacks, retained) {
                let common = piece.common_mut();
                common.handle = Handle::NULL;
                common.owner_handle = br_handle;
                common.xdictionary_handle = None;
                common.reactors.clear();
                let _ = parent.add_entity(piece);
            }
        }
    }
    Some(name)
}

fn attrib_to_text(attrib: AttributeEntity) -> Text {
    Text {
        common: attrib.common,
        value: attrib.value,
        insertion_point: attrib.insertion_point,
        height: attrib.height,
        rotation: attrib.rotation,
        style: attrib.text_style,
        normal: attrib.normal,
        ..Text::default()
    }
}

/// Clip one entity to `polygon` (block-definition XY space). Returns zero or
/// more replacement entities; unsupported types are retained and counted.
fn clip_entity(
    entity: EntityType,
    polygon: &[Vector2],
    fallbacks: &mut usize,
    retained: &mut usize,
) -> Vec<EntityType> {
    match entity {
        EntityType::Line(line) => clip_segment(line.start, line.end, polygon)
            .into_iter()
            .map(|(start, end)| {
                let mut piece = line.clone();
                piece.start = start;
                piece.end = end;
                EntityType::Line(piece)
            })
            .collect(),
        EntityType::LwPolyline(poly) => {
            if !planar(poly.normal) || poly.vertices.len() < 2 {
                *retained += 1;
                return vec![EntityType::LwPolyline(poly)];
            }
            let pts: Vec<Vector3> = poly
                .vertices
                .iter()
                .map(|v| Vector3::new(v.location.x, v.location.y, poly.elevation))
                .collect();
            let bulges: Vec<f64> = poly.vertices.iter().map(|v| v.bulge).collect();
            if polyline_all_inside(&pts, &bulges, poly.is_closed, polygon) {
                return vec![EntityType::LwPolyline(poly)];
            }
            if bulges.iter().any(|b| b.abs() > 1e-12) {
                *fallbacks += 1;
            }
            let pieces: Vec<(Vector3, Vector3)> = densify(&pts, &bulges, poly.is_closed)
                .into_iter()
                .flat_map(|(a, b)| clip_segment(a, b, polygon))
                .collect();
            chain_runs(&pieces)
                .into_iter()
                .map(|run| {
                    let mut out = poly.clone();
                    out.vertices = run
                        .iter()
                        .map(|p| LwVertex::new(Vector2::new(p.x, p.y)))
                        .collect();
                    out.is_closed = false;
                    EntityType::LwPolyline(out)
                })
                .collect()
        }
        EntityType::Polyline2D(poly) => {
            if !planar(poly.normal) || poly.vertices.len() < 2 {
                *retained += 1;
                return vec![EntityType::Polyline2D(poly)];
            }
            let pts: Vec<Vector3> = poly.vertices.iter().map(|v| v.location).collect();
            let bulges: Vec<f64> = poly.vertices.iter().map(|v| v.bulge).collect();
            if polyline_all_inside(&pts, &bulges, poly.flags.is_closed(), polygon) {
                return vec![EntityType::Polyline2D(poly)];
            }
            if bulges.iter().any(|b| b.abs() > 1e-12) {
                *fallbacks += 1;
            }
            let pieces: Vec<(Vector3, Vector3)> =
                densify(&pts, &bulges, poly.flags.is_closed())
                    .into_iter()
                    .flat_map(|(a, b)| clip_segment(a, b, polygon))
                    .collect();
            let template = poly.vertices[0].clone();
            chain_runs(&pieces)
                .into_iter()
                .map(|run| {
                    let mut out = poly.clone();
                    out.flags = PolylineFlags::new();
                    out.vertices = run
                        .iter()
                        .map(|p| Vertex2D {
                            location: *p,
                            bulge: 0.0,
                            ..template.clone()
                        })
                        .collect();
                    EntityType::Polyline2D(out)
                })
                .collect()
        }
        EntityType::Polyline3D(poly) => {
            if poly.vertices.len() < 2 {
                *retained += 1;
                return vec![EntityType::Polyline3D(poly)];
            }
            let pts: Vec<Vector3> = poly.vertices.iter().map(|v| v.position).collect();
            let closed = poly.flags.closed;
            if polyline_all_inside(&pts, &[], closed, polygon) {
                return vec![EntityType::Polyline3D(poly)];
            }
            let pieces: Vec<(Vector3, Vector3)> = densify(&pts, &[], closed)
                .into_iter()
                .flat_map(|(a, b)| clip_segment(a, b, polygon))
                .collect();
            let template = poly.vertices[0].clone();
            chain_runs(&pieces)
                .into_iter()
                .map(|run| {
                    let mut out = poly.clone();
                    out.flags.closed = false;
                    out.flags.spline_fit = false;
                    out.vertices = run
                        .iter()
                        .map(|p| {
                            let mut vertex = template.clone();
                            vertex.position = *p;
                            vertex.handle = Handle::NULL;
                            vertex
                        })
                        .collect();
                    EntityType::Polyline3D(out)
                })
                .collect()
        }
        EntityType::Circle(circle) => {
            if !planar(circle.normal) {
                *retained += 1;
                return vec![EntityType::Circle(circle)];
            }
            let samples = circle_samples(circle.center, circle.radius, 72);
            if samples
                .iter()
                .all(|p| point_in_polygon(polygon, Vector2::new(p.x, p.y)))
            {
                return vec![EntityType::Circle(circle)];
            }
            let pieces = clip_closed_samples(&samples, polygon);
            if pieces.is_empty() {
                return Vec::new();
            }
            *fallbacks += 1;
            runs_to_lwpolylines(&pieces, circle.common.clone(), circle.center.z)
        }
        EntityType::Arc(arc) => {
            if !planar(arc.normal) {
                *retained += 1;
                return vec![EntityType::Arc(arc)];
            }
            let samples = arc_samples(&arc);
            if samples
                .iter()
                .all(|p| point_in_polygon(polygon, Vector2::new(p.x, p.y)))
            {
                return vec![EntityType::Arc(arc)];
            }
            let pieces: Vec<(Vector3, Vector3)> = samples
                .windows(2)
                .flat_map(|w| clip_segment(w[0], w[1], polygon))
                .collect();
            if pieces.is_empty() {
                return Vec::new();
            }
            *fallbacks += 1;
            runs_to_lwpolylines(&pieces, arc.common.clone(), arc.center.z)
        }
        EntityType::Point(point) => {
            if point_in_polygon(polygon, Vector2::new(point.location.x, point.location.y)) {
                vec![EntityType::Point(point)]
            } else {
                Vec::new()
            }
        }
        EntityType::Text(text) => {
            if point_in_polygon(
                polygon,
                Vector2::new(text.insertion_point.x, text.insertion_point.y),
            ) {
                vec![EntityType::Text(text)]
            } else {
                Vec::new()
            }
        }
        EntityType::MText(mtext) => {
            if point_in_polygon(
                polygon,
                Vector2::new(mtext.insertion_point.x, mtext.insertion_point.y),
            ) {
                vec![EntityType::MText(mtext)]
            } else {
                Vec::new()
            }
        }
        EntityType::AttributeEntity(attrib) => {
            if point_in_polygon(
                polygon,
                Vector2::new(attrib.insertion_point.x, attrib.insertion_point.y),
            ) {
                vec![EntityType::AttributeEntity(attrib)]
            } else {
                Vec::new()
            }
        }
        EntityType::AttributeDefinition(attdef) => {
            if point_in_polygon(
                polygon,
                Vector2::new(attdef.insertion_point.x, attdef.insertion_point.y),
            ) {
                vec![EntityType::AttributeDefinition(attdef)]
            } else {
                Vec::new()
            }
        }
        EntityType::Shape(shape) => {
            if point_in_polygon(
                polygon,
                Vector2::new(shape.insertion_point.x, shape.insertion_point.y),
            ) {
                vec![EntityType::Shape(shape)]
            } else {
                Vec::new()
            }
        }
        other => {
            *retained += 1;
            vec![other]
        }
    }
}

// ═══════════════════════════════════════════════════════════════
//  Planar clipping helpers
// ═══════════════════════════════════════════════════════════════

fn planar(normal: Vector3) -> bool {
    normal.x.abs() < 1e-6 && normal.y.abs() < 1e-6 && normal.z > 0.0
}

pub(crate) fn point_in_polygon(polygon: &[Vector2], p: Vector2) -> bool {
    if polygon.len() < 3 {
        return false;
    }
    let mut inside = false;
    let mut j = polygon.len() - 1;
    for i in 0..polygon.len() {
        let a = polygon[i];
        let b = polygon[j];
        if dist_point_segment(p, a, b) < 1e-9 {
            return true; // boundary counts as inside
        }
        if (a.y > p.y) != (b.y > p.y) {
            let x = a.x + (p.y - a.y) * (b.x - a.x) / (b.y - a.y);
            if p.x < x {
                inside = !inside;
            }
        }
        j = i;
    }
    inside
}

fn dist_point_segment(p: Vector2, a: Vector2, b: Vector2) -> f64 {
    let dx = b.x - a.x;
    let dy = b.y - a.y;
    let len2 = dx * dx + dy * dy;
    let t = if len2 < 1e-24 {
        0.0
    } else {
        (((p.x - a.x) * dx + (p.y - a.y) * dy) / len2).clamp(0.0, 1.0)
    };
    let px = a.x + t * dx - p.x;
    let py = a.y + t * dy - p.y;
    (px * px + py * py).sqrt()
}

/// Parameter along `a→b` where it crosses segment `c→d`, if within both.
fn intersection_param(a: Vector2, b: Vector2, c: Vector2, d: Vector2) -> Option<f64> {
    let rx = b.x - a.x;
    let ry = b.y - a.y;
    let sx = d.x - c.x;
    let sy = d.y - c.y;
    let denom = rx * sy - ry * sx;
    if denom.abs() < 1e-12 {
        return None;
    }
    let qx = c.x - a.x;
    let qy = c.y - a.y;
    let t = (qx * sy - qy * sx) / denom;
    let u = (qx * ry - qy * rx) / denom;
    if (-1e-9..=1.0 + 1e-9).contains(&t) && (-1e-9..=1.0 + 1e-9).contains(&u) {
        Some(t.clamp(0.0, 1.0))
    } else {
        None
    }
}

fn lerp3(a: Vector3, b: Vector3, t: f64) -> Vector3 {
    Vector3::new(
        a.x + (b.x - a.x) * t,
        a.y + (b.y - a.y) * t,
        a.z + (b.z - a.z) * t,
    )
}

/// Keep the portions of segment `a→b` inside the polygon (XY test, Z lerped).
fn clip_segment(a: Vector3, b: Vector3, polygon: &[Vector2]) -> Vec<(Vector3, Vector3)> {
    let a2 = Vector2::new(a.x, a.y);
    let b2 = Vector2::new(b.x, b.y);
    if point_in_polygon(polygon, a2) && point_in_polygon(polygon, b2) {
        return vec![(a, b)];
    }
    let mut ts = vec![0.0_f64, 1.0];
    let mut j = polygon.len() - 1;
    for i in 0..polygon.len() {
        if let Some(t) = intersection_param(a2, b2, polygon[i], polygon[j]) {
            ts.push(t);
        }
        j = i;
    }
    ts.sort_by(f64::total_cmp);
    ts.dedup_by(|x, y| (*x - *y).abs() < 1e-12);
    let mut out = Vec::new();
    for window in ts.windows(2) {
        let (t0, t1) = (window[0], window[1]);
        if t1 - t0 < 1e-12 {
            continue;
        }
        let mid = lerp3(a, b, (t0 + t1) * 0.5);
        if point_in_polygon(polygon, Vector2::new(mid.x, mid.y)) {
            out.push((lerp3(a, b, t0), lerp3(a, b, t1)));
        }
    }
    out
}

/// Chain consecutive kept pieces into continuous vertex runs.
fn chain_runs(pieces: &[(Vector3, Vector3)]) -> Vec<Vec<Vector3>> {
    let mut runs: Vec<Vec<Vector3>> = Vec::new();
    for (a, b) in pieces {
        if let Some(last) = runs.last_mut() {
            if let Some(end) = last.last() {
                if (end.x - a.x).abs() < 1e-9
                    && (end.y - a.y).abs() < 1e-9
                    && (end.z - a.z).abs() < 1e-9
                {
                    last.push(*b);
                    continue;
                }
            }
        }
        runs.push(vec![*a, *b]);
    }
    runs
}

/// Sample points along a bulge arc from `p0` to `p1` (excluding `p0`).
fn bulge_arc_points(p0: Vector2, p1: Vector2, bulge: f64, n: usize) -> Vec<Vector2> {
    let dx = p1.x - p0.x;
    let dy = p1.y - p0.y;
    let len = (dx * dx + dy * dy).sqrt();
    if len < 1e-12 || bulge.abs() < 1e-12 {
        return vec![p1];
    }
    let theta = 4.0 * bulge.atan();
    let half = theta * 0.5;
    let radius = (len / (2.0 * half.sin())).abs();
    let h = (len * 0.5) / half.tan();
    let cx = (p0.x + p1.x) * 0.5 - dy / len * h;
    let cy = (p0.y + p1.y) * 0.5 + dx / len * h;
    let a0 = (p0.y - cy).atan2(p0.x - cx);
    (1..=n)
        .map(|k| {
            let angle = a0 + theta * k as f64 / n as f64;
            Vector2::new(cx + radius * angle.cos(), cy + radius * angle.sin())
        })
        .collect()
}

/// Split a vertex list into straight sub-segments, sampling bulge arcs.
fn densify(pts: &[Vector3], bulges: &[f64], closed: bool) -> Vec<(Vector3, Vector3)> {
    let n = pts.len();
    if n < 2 {
        return Vec::new();
    }
    let count = if closed { n } else { n - 1 };
    let mut out = Vec::new();
    for i in 0..count {
        let p0 = pts[i];
        let p1 = pts[(i + 1) % n];
        let bulge = bulges.get(i).copied().unwrap_or(0.0);
        if bulge.abs() < 1e-12 {
            out.push((p0, p1));
        } else {
            let arc = bulge_arc_points(
                Vector2::new(p0.x, p0.y),
                Vector2::new(p1.x, p1.y),
                bulge,
                16,
            );
            let mut prev = p0;
            for (k, q) in arc.iter().enumerate() {
                let t = (k + 1) as f64 / arc.len() as f64;
                let cur = Vector3::new(q.x, q.y, p0.z + (p1.z - p0.z) * t);
                out.push((prev, cur));
                prev = cur;
            }
        }
    }
    out
}

fn polyline_all_inside(
    pts: &[Vector3],
    bulges: &[f64],
    closed: bool,
    polygon: &[Vector2],
) -> bool {
    if pts
        .iter()
        .any(|p| !point_in_polygon(polygon, Vector2::new(p.x, p.y)))
    {
        return false;
    }
    let n = pts.len();
    let count = if closed { n } else { n.saturating_sub(1) };
    for i in 0..count {
        let bulge = bulges.get(i).copied().unwrap_or(0.0);
        if bulge.abs() > 1e-12 {
            let p0 = pts[i];
            let p1 = pts[(i + 1) % n];
            for q in bulge_arc_points(
                Vector2::new(p0.x, p0.y),
                Vector2::new(p1.x, p1.y),
                bulge,
                8,
            ) {
                if !point_in_polygon(polygon, q) {
                    return false;
                }
            }
        }
    }
    true
}

fn circle_samples(center: Vector3, radius: f64, n: usize) -> Vec<Vector3> {
    (0..n)
        .map(|i| {
            let angle = 2.0 * std::f64::consts::PI * i as f64 / n as f64;
            Vector3::new(
                center.x + radius * angle.cos(),
                center.y + radius * angle.sin(),
                center.z,
            )
        })
        .collect()
}

fn arc_samples(arc: &Arc) -> Vec<Vector3> {
    let mut sweep = arc.end_angle - arc.start_angle;
    if sweep <= 1e-12 {
        sweep += 2.0 * std::f64::consts::PI;
    }
    let n = ((sweep / (std::f64::consts::PI / 36.0)).ceil() as usize).clamp(8, 256);
    (0..=n)
        .map(|i| {
            let angle = arc.start_angle + sweep * i as f64 / n as f64;
            Vector3::new(
                arc.center.x + arc.radius * angle.cos(),
                arc.center.y + arc.radius * angle.sin(),
                arc.center.z,
            )
        })
        .collect()
}

fn clip_closed_samples(samples: &[Vector3], polygon: &[Vector2]) -> Vec<(Vector3, Vector3)> {
    let n = samples.len();
    (0..n)
        .flat_map(|i| clip_segment(samples[i], samples[(i + 1) % n], polygon))
        .collect()
}

fn runs_to_lwpolylines(
    pieces: &[(Vector3, Vector3)],
    common: crate::entities::EntityCommon,
    elevation: f64,
) -> Vec<EntityType> {
    chain_runs(pieces)
        .into_iter()
        .map(|run| {
            let mut out = LwPolyline::new();
            out.common = common.clone();
            out.elevation = elevation;
            out.vertices = run
                .iter()
                .map(|p| LwVertex::new(Vector2::new(p.x, p.y)))
                .collect();
            EntityType::LwPolyline(out)
        })
        .collect()
}