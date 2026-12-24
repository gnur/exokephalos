use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};

const MAX_SOURCE_BYTES: usize = 64 * 1024;
const MAX_NODES: usize = 256;
const MAX_PREP_ITEMS: usize = 32;
const MAX_DEPTH: usize = 64;
const MAX_LABEL_CHARS: usize = 1024;
const MAX_SVG_BYTES: usize = 2 * 1024 * 1024;
const MAX_CACHE_BYTES: u64 = 32 * 1024 * 1024;
const CACHE_VERSION: &str = "v1";
const ROW_HEIGHT: f64 = 56.0;
const COLUMN_WIDTH: f64 = 190.0;
const LEFT: f64 = 16.0;

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct RecipeGridDoc {
    pub title: String,
    #[serde(rename = "yield")]
    pub yield_text: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub prep: Vec<String>,
    pub nodes: Vec<RecipeGridNode>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct RecipeGridNode {
    pub id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub qty: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub unit: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub op: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub inputs: Option<Vec<String>>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RecipeGridError {
    pub message: String,
}

impl std::fmt::Display for RecipeGridError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for RecipeGridError {}

fn invalid(message: impl Into<String>) -> RecipeGridError {
    RecipeGridError {
        message: message.into(),
    }
}

pub fn parse_recipe_grid(source: &str) -> Result<RecipeGridDoc, RecipeGridError> {
    if source.len() > MAX_SOURCE_BYTES {
        return Err(invalid(format!(
            "recipe block exceeds {MAX_SOURCE_BYTES} bytes"
        )));
    }
    let doc: RecipeGridDoc = serde_yaml::from_str(source)
        .map_err(|error| invalid(format!("recipe block is not valid YAML/JSON: {error}")))?;
    validate_recipe_grid(&doc)?;
    Ok(doc)
}

#[derive(Clone, Copy, Debug)]
struct Span {
    min: usize,
    max: usize,
    depth: usize,
}

pub fn validate_recipe_grid(doc: &RecipeGridDoc) -> Result<(), RecipeGridError> {
    layout_nodes(doc).map(|_| ())
}

#[allow(clippy::items_after_statements, clippy::too_many_lines)]
fn layout_nodes(doc: &RecipeGridDoc) -> Result<BTreeMap<String, Span>, RecipeGridError> {
    if doc.title.trim().is_empty() || doc.yield_text.trim().is_empty() {
        return Err(invalid("recipe title and yield must be nonempty"));
    }
    check_label("title", &doc.title)?;
    check_label("yield", &doc.yield_text)?;
    for (index, prep) in doc.prep.iter().enumerate() {
        check_label(&format!("prep[{index}]"), prep)?;
        if prep.trim().is_empty() {
            return Err(invalid(format!("prep[{index}] must be nonempty")));
        }
    }
    if doc.prep.len() > MAX_PREP_ITEMS {
        return Err(invalid(format!(
            "recipe may contain at most {MAX_PREP_ITEMS} prep items"
        )));
    }
    if doc.nodes.is_empty() || doc.nodes.len() > MAX_NODES {
        return Err(invalid(format!(
            "recipe must contain between 1 and {MAX_NODES} nodes"
        )));
    }

    let mut ids = BTreeMap::new();
    for (index, node) in doc.nodes.iter().enumerate() {
        check_label(&format!("nodes[{index}].id"), &node.id)?;
        if ids.insert(node.id.as_str(), index).is_some() {
            return Err(invalid(format!("duplicate node id: {}", node.id)));
        }
        match (&node.name, &node.op, &node.inputs) {
            (Some(name), None, None) => {
                check_label(&format!("node {} name", node.id), name)?;
                if name.trim().is_empty() {
                    return Err(invalid(format!("ingredient {} needs a name", node.id)));
                }
                if node.qty.is_some_and(|qty| !qty.is_finite() || qty < 0.0) {
                    return Err(invalid(format!(
                        "ingredient {} quantity must be finite and nonnegative",
                        node.id
                    )));
                }
                if let Some(unit) = &node.unit {
                    check_label(&format!("node {} unit", node.id), unit)?;
                }
            }
            (None, Some(op), Some(inputs)) => {
                check_label(&format!("node {} operation", node.id), op)?;
                if op.trim().is_empty() || inputs.is_empty() {
                    return Err(invalid(format!(
                        "operation {} needs a label and at least one input",
                        node.id
                    )));
                }
                if node.qty.is_some() || node.unit.is_some() {
                    return Err(invalid(format!(
                        "operation {} cannot have ingredient quantity or unit fields",
                        node.id
                    )));
                }
            }
            _ => {
                return Err(invalid(format!(
                    "node {} must be either an ingredient (name) or operation (op and inputs)",
                    node.id
                )));
            }
        }
    }

    let mut consumers = vec![0_usize; doc.nodes.len()];
    for node in &doc.nodes {
        if let Some(inputs) = &node.inputs {
            let mut unique = BTreeSet::new();
            for input in inputs {
                if !unique.insert(input) {
                    return Err(invalid(format!(
                        "operation {} repeats input {input}",
                        node.id
                    )));
                }
                let Some(&index) = ids.get(input.as_str()) else {
                    return Err(invalid(format!(
                        "operation {} references missing node {input}",
                        node.id
                    )));
                };
                if input == &node.id {
                    return Err(invalid(format!("node {} cannot input itself", node.id)));
                }
                consumers[index] += 1;
            }
        }
    }
    if consumers.iter().any(|count| *count > 1) {
        let index = consumers.iter().position(|count| *count > 1).unwrap();
        return Err(invalid(format!(
            "node {} has multiple consumers; split reused ingredients into explicit portions",
            doc.nodes[index].id
        )));
    }
    let roots = consumers
        .iter()
        .enumerate()
        .filter_map(|(index, count)| (*count == 0).then_some(index))
        .collect::<Vec<_>>();
    if roots.len() != 1 {
        return Err(invalid("recipe must have exactly one final output node"));
    }
    let root = roots[0];
    if doc.nodes[root].op.is_none() {
        return Err(invalid("the final recipe output must be an operation"));
    }

    let mut state = vec![0_u8; doc.nodes.len()];
    let mut spans = vec![None; doc.nodes.len()];
    let mut ordered_leaves = Vec::new();
    fn visit(
        index: usize,
        doc: &RecipeGridDoc,
        ids: &BTreeMap<&str, usize>,
        state: &mut [u8],
        spans: &mut [Option<Span>],
        leaves: &mut Vec<usize>,
        level: usize,
    ) -> Result<Span, RecipeGridError> {
        if level > MAX_DEPTH {
            return Err(invalid(format!("recipe graph exceeds depth {MAX_DEPTH}")));
        }
        if state[index] == 1 {
            return Err(invalid(format!(
                "cycle detected at node {}",
                doc.nodes[index].id
            )));
        }
        if state[index] == 2 {
            return spans[index].ok_or_else(|| invalid("invalid repeated graph node"));
        }
        state[index] = 1;
        let span = if let Some(inputs) = &doc.nodes[index].inputs {
            let mut input_spans = Vec::with_capacity(inputs.len());
            for input in inputs {
                let child = *ids
                    .get(input.as_str())
                    .ok_or_else(|| invalid(format!("missing node {input}")))?;
                input_spans.push(visit(child, doc, ids, state, spans, leaves, level + 1)?);
            }
            let min = input_spans.iter().map(|span| span.min).min().unwrap();
            let max = input_spans.iter().map(|span| span.max).max().unwrap();
            let covered = input_spans
                .iter()
                .map(|span| span.max - span.min + 1)
                .sum::<usize>();
            if max - min + 1 != covered {
                return Err(invalid(format!(
                    "operation {} combines noncontiguous ingredient spans",
                    doc.nodes[index].id
                )));
            }
            Span {
                min,
                max,
                depth: input_spans.iter().map(|span| span.depth).max().unwrap() + 1,
            }
        } else {
            let row = leaves.len();
            leaves.push(index);
            Span {
                min: row,
                max: row,
                depth: 0,
            }
        };
        state[index] = 2;
        spans[index] = Some(span);
        Ok(span)
    }

    let _root_span = visit(
        root,
        doc,
        &ids,
        &mut state,
        &mut spans,
        &mut ordered_leaves,
        0,
    )?;
    if state.iter().any(|state| *state != 2) {
        // Walk disconnected components to report cycles before the simpler reachability error.
        for index in 0..doc.nodes.len() {
            if state[index] == 0 {
                let _ = visit(
                    index,
                    doc,
                    &ids,
                    &mut state,
                    &mut spans,
                    &mut ordered_leaves,
                    0,
                )?;
            }
        }
        return Err(invalid(
            "recipe contains nodes disconnected from its final output",
        ));
    }
    Ok(doc
        .nodes
        .iter()
        .enumerate()
        .map(|(index, node)| (node.id.clone(), spans[index].unwrap()))
        .collect())
}

fn check_label(path: &str, value: &str) -> Result<(), RecipeGridError> {
    if value.chars().count() > MAX_LABEL_CHARS {
        return Err(invalid(format!(
            "{path} exceeds {MAX_LABEL_CHARS} characters"
        )));
    }
    Ok(())
}

pub fn serialize_recipe_grid(doc: &RecipeGridDoc) -> Result<String, RecipeGridError> {
    validate_recipe_grid(doc)?;
    serde_yaml::to_string(doc).map_err(|error| invalid(format!("serialize recipe: {error}")))
}

pub fn scale_recipe_grid(
    doc: &RecipeGridDoc,
    factor: f64,
) -> Result<RecipeGridDoc, RecipeGridError> {
    validate_recipe_grid(doc)?;
    if !factor.is_finite() || factor <= 0.0 {
        return Err(invalid("scale factor must be finite and greater than zero"));
    }
    let mut scaled = doc.clone();
    for node in &mut scaled.nodes {
        if let Some(qty) = &mut node.qty {
            *qty *= factor;
            if !qty.is_finite() {
                return Err(invalid(format!("scaled quantity overflow for {}", node.id)));
            }
        }
    }
    Ok(scaled)
}

#[derive(Default)]
pub struct RecipeGridBuilder {
    title: String,
    yield_text: String,
    prep: Vec<String>,
    nodes: Vec<RecipeGridNode>,
}

impl RecipeGridBuilder {
    #[must_use]
    pub fn new(title: impl Into<String>, yield_text: impl Into<String>) -> Self {
        Self {
            title: title.into(),
            yield_text: yield_text.into(),
            ..Self::default()
        }
    }

    pub fn prep(&mut self, text: impl Into<String>) -> &mut Self {
        self.prep.push(text.into());
        self
    }

    pub fn ingredient(
        &mut self,
        id: impl Into<String>,
        name: impl Into<String>,
        qty: Option<f64>,
        unit: Option<String>,
    ) -> &mut Self {
        self.nodes.push(RecipeGridNode {
            id: id.into(),
            qty,
            unit,
            name: Some(name.into()),
            op: None,
            inputs: None,
        });
        self
    }

    pub fn operation(
        &mut self,
        id: impl Into<String>,
        op: impl Into<String>,
        inputs: impl IntoIterator<Item = impl Into<String>>,
    ) -> &mut Self {
        self.nodes.push(RecipeGridNode {
            id: id.into(),
            qty: None,
            unit: None,
            name: None,
            op: Some(op.into()),
            inputs: Some(inputs.into_iter().map(Into::into).collect()),
        });
        self
    }

    pub fn build(self) -> Result<RecipeGridDoc, RecipeGridError> {
        let doc = RecipeGridDoc {
            title: self.title,
            yield_text: self.yield_text,
            prep: self.prep,
            nodes: self.nodes,
        };
        validate_recipe_grid(&doc)?;
        Ok(doc)
    }
}

pub struct RecipeGridCache {
    root: PathBuf,
    lock: Mutex<()>,
}

impl RecipeGridCache {
    pub fn new(state_dir: &Path) -> std::io::Result<Self> {
        let root = state_dir
            .join("cache")
            .join("recipe-grid")
            .join(CACHE_VERSION);
        std::fs::create_dir_all(&root)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o700))?;
        }
        Ok(Self {
            root,
            lock: Mutex::new(()),
        })
    }

    pub fn render(&self, source: &str) -> Result<Vec<u8>, RecipeGridError> {
        let normalized = source.replace("\r\n", "\n").replace('\r', "\n");
        let hash = format!("{:x}", Sha256::digest(normalized.as_bytes()));
        let path = self.root.join(format!("{hash}.svg"));
        let _guard = self
            .lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if std::fs::metadata(&path).is_ok_and(|metadata| metadata.len() <= MAX_SVG_BYTES as u64)
            && let Ok(bytes) = std::fs::read(&path)
            && bytes.starts_with(b"<svg ")
            && bytes.ends_with(b"</svg>\n")
        {
            return Ok(bytes);
        }
        let doc = parse_recipe_grid(&normalized)?;
        let svg = render_svg(&doc)?;
        if svg.len() > MAX_SVG_BYTES {
            return Err(invalid("rendered recipe SVG exceeds the size limit"));
        }
        self.write_atomic(&path, &svg);
        self.prune_cache();
        Ok(svg.into_bytes())
    }

    fn write_atomic(&self, path: &Path, svg: &str) {
        static NEXT_TEMP: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let suffix = NEXT_TEMP.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let temp = self
            .root
            .join(format!(".tmp-{}-{suffix}", std::process::id()));
        let result = (|| -> std::io::Result<()> {
            let mut options = std::fs::OpenOptions::new();
            options.write(true).create_new(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt as _;
                options.mode(0o600);
            }
            let mut file = options.open(&temp)?;
            std::io::Write::write_all(&mut file, svg.as_bytes())?;
            file.sync_all()?;
            std::fs::rename(&temp, path)?;
            Ok(())
        })();
        if result.is_err() {
            let _ = std::fs::remove_file(temp);
        }
    }

    fn prune_cache(&self) {
        let Ok(entries) = std::fs::read_dir(&self.root) else {
            return;
        };
        let now = std::time::SystemTime::now();
        let mut files = entries
            .flatten()
            .filter_map(|entry| {
                let metadata = entry.metadata().ok()?;
                if !metadata.is_file() || entry.path().extension().is_none_or(|ext| ext != "svg") {
                    return None;
                }
                Some((entry.path(), metadata.len(), metadata.modified().ok()?))
            })
            .collect::<Vec<_>>();
        files.retain(|(path, _, modified)| {
            if now.duration_since(*modified).unwrap_or_default()
                > std::time::Duration::from_secs(30 * 24 * 60 * 60)
            {
                let _ = std::fs::remove_file(path);
                false
            } else {
                true
            }
        });
        let mut total = files.iter().map(|(_, size, _)| *size).sum::<u64>();
        files.sort_by_key(|(_, _, modified)| *modified);
        for (path, size, _) in files {
            if total <= MAX_CACHE_BYTES {
                break;
            }
            if std::fs::remove_file(path).is_ok() {
                total = total.saturating_sub(size);
            }
        }
    }
}

#[allow(
    clippy::cast_precision_loss,
    clippy::needless_range_loop,
    clippy::too_many_lines,
    clippy::write_with_newline
)]
fn render_svg(doc: &RecipeGridDoc) -> Result<String, RecipeGridError> {
    let spans = layout_nodes(doc)?;
    let leaves = ordered_leaves(doc)?;
    let rows = leaves.len().max(1);
    let max_depth = spans.values().map(|span| span.depth).max().unwrap_or(0);
    let prep_height = doc.prep.len() as f64 * 20.0;
    let table_top = 92.0 + prep_height;
    let height = (table_top + rows as f64 * ROW_HEIGHT + 22.0).ceil();
    let width = (LEFT * 2.0 + (max_depth + 1) as f64 * COLUMN_WIDTH).ceil();
    let mut output = String::new();
    write!(
        output,
        "<svg xmlns=\"http://www.w3.org/2000/svg\" role=\"img\" aria-labelledby=\"title desc\" viewBox=\"0 0 {width:.0} {height:.0}\" width=\"{width:.0}\" height=\"{height:.0}\">\n"
    )
    .map_err(|_| invalid("could not create SVG"))?;
    output.push_str("<title id=\"title\">");
    escape_xml(&mut output, &doc.title);
    output.push_str("</title><desc id=\"desc\">Recipe merge table with ingredients, preparation notes, and ordered operations.</desc>\n");
    output.push_str("<style>text{font-family:Inter,system-ui,-apple-system,Segoe UI,sans-serif;fill:#eeedfe}.title-text{font-size:24px}.meta{fill:#afa9ec;font-size:13px}.grid{fill:#16142a;stroke:#6a61d6;stroke-width:1.5}.ingredient{fill:#1e1b38;stroke:#6a61d6;stroke-width:1.5}.wire{fill:none;stroke:#afa9ec;stroke-width:2}.label{font-size:13px}.small{font-size:11px;fill:#afa9ec}</style>\n");
    text_element(
        &mut output,
        16.0,
        25.0,
        "title-text",
        &truncate_label(&doc.title, 88),
        &doc.title,
    );
    text_element(
        &mut output,
        16.0,
        49.0,
        "meta",
        &truncate_label(&format!("Yield: {}", doc.yield_text), 100),
        &format!("Yield: {}", doc.yield_text),
    );
    let mut prep_y = 68.0;
    for prep in &doc.prep {
        text_element(
            &mut output,
            16.0,
            prep_y,
            "small",
            &truncate_label(&format!("Prep: {prep}"), 108),
            &format!("Prep: {prep}"),
        );
        prep_y += 20.0;
    }

    for row in 0..rows {
        let y = table_top + row as f64 * ROW_HEIGHT;
        output.push_str("<rect class=\"ingredient\" rx=\"4\" x=\"");
        write!(
            output,
            "{LEFT:.1}\" y=\"{y:.1}\" width=\"{:.1}\" height=\"{:.1}\"/>\n",
            COLUMN_WIDTH - 12.0,
            ROW_HEIGHT - 6.0
        )
        .map_err(|_| invalid("could not create SVG"))?;
        let node = &doc.nodes[leaves[row]];
        let mut label = String::new();
        if let Some(qty) = node.qty {
            let _ = write!(label, "{} ", format_qty(qty));
        }
        if let Some(unit) = node.unit.as_deref().filter(|unit| !unit.is_empty()) {
            label.push_str(unit);
            label.push(' ');
        }
        label.push_str(node.name.as_deref().unwrap_or_default());
        text_element(
            &mut output,
            LEFT + 9.0,
            y + 22.0,
            "label",
            &truncate_label(&label, 23),
            &label,
        );
        if row + 1 < rows {
            let separator_y = y + ROW_HEIGHT;
            write!(output, "<path class=\"wire\" opacity=\".18\" d=\"M {LEFT:.1} {separator_y:.1} H {width:.1}\"/>\n")
                .map_err(|_| invalid("could not create SVG"))?;
        }
    }

    for node in &doc.nodes {
        let Some(inputs) = &node.inputs else {
            continue;
        };
        let span = spans[&node.id];
        let x = LEFT + span.depth as f64 * COLUMN_WIDTH;
        let y = table_top + span.min as f64 * ROW_HEIGHT;
        let h = (span.max - span.min + 1) as f64 * ROW_HEIGHT - 6.0;
        for input in inputs {
            let source = doc
                .nodes
                .iter()
                .find(|candidate| candidate.id == *input)
                .ok_or_else(|| invalid(format!("missing input node {input}")))?;
            let source_span = spans[&source.id];
            let source_x = LEFT + (source_span.depth + 1) as f64 * COLUMN_WIDTH - 12.0;
            let source_y =
                table_top + (source_span.min + source_span.max + 1) as f64 * ROW_HEIGHT / 2.0 - 3.0;
            let target_y = table_top + (span.min + span.max + 1) as f64 * ROW_HEIGHT / 2.0 - 3.0;
            write!(output, "<path class=\"wire\" d=\"M {source_x:.1} {source_y:.1} H {x:.1} V {target_y:.1}\"/>\n")
                .map_err(|_| invalid("could not create SVG"))?;
        }
        write!(output, "<rect class=\"grid\" rx=\"4\" x=\"{x:.1}\" y=\"{y:.1}\" width=\"{:.1}\" height=\"{h:.1}\"/>\n", COLUMN_WIDTH - 12.0)
            .map_err(|_| invalid("could not create SVG"))?;
        let label = node.op.as_deref().unwrap_or_default();
        let mut wrapped = wrap_label(label, 22);
        if wrapped.len() > 2 {
            wrapped.truncate(2);
            wrapped[1] = truncate_label(&wrapped[1], 21);
            if !wrapped[1].ends_with('…') {
                wrapped[1].push('…');
            }
        }
        let line_height = 16.0;
        let start_y = table_top + (span.min + span.max + 1) as f64 * ROW_HEIGHT / 2.0
            - (wrapped.len().saturating_sub(1) as f64 * line_height / 2.0)
            + 4.0;
        for (line_index, line) in wrapped.iter().enumerate() {
            text_element(
                &mut output,
                x + 9.0,
                start_y + line_index as f64 * line_height,
                "label",
                line,
                label,
            );
        }
    }
    output.push_str("</svg>\n");
    Ok(output)
}

#[allow(clippy::items_after_statements)]
fn ordered_leaves(doc: &RecipeGridDoc) -> Result<Vec<usize>, RecipeGridError> {
    let spans = layout_nodes(doc)?;
    let root = doc
        .nodes
        .iter()
        .find(|node| {
            spans[&node.id].depth == spans.values().map(|span| span.depth).max().unwrap_or(0)
        })
        .ok_or_else(|| invalid("recipe has no final node"))?;
    let ids = doc
        .nodes
        .iter()
        .enumerate()
        .map(|(index, node)| (node.id.as_str(), index))
        .collect::<BTreeMap<_, _>>();
    let mut leaves = Vec::new();
    fn walk(
        index: usize,
        doc: &RecipeGridDoc,
        ids: &BTreeMap<&str, usize>,
        leaves: &mut Vec<usize>,
    ) -> Result<(), RecipeGridError> {
        let node = &doc.nodes[index];
        if let Some(inputs) = &node.inputs {
            for input in inputs {
                walk(ids[input.as_str()], doc, ids, leaves)?;
            }
        } else {
            leaves.push(index);
        }
        Ok(())
    }
    walk(ids[root.id.as_str()], doc, &ids, &mut leaves)?;
    Ok(leaves)
}

fn text_element(output: &mut String, x: f64, y: f64, class: &str, text: &str, full_text: &str) {
    let _ = write!(
        output,
        "<text class=\"{class}\" x=\"{x:.1}\" y=\"{y:.1}\"><title>"
    );
    escape_xml(output, full_text);
    output.push_str("</title>");
    escape_xml(output, text);
    output.push_str("</text>\n");
}

fn truncate_label(value: &str, max_chars: usize) -> String {
    let mut chars = value.chars();
    let prefix = chars.by_ref().take(max_chars).collect::<String>();
    if chars.next().is_some() {
        format!(
            "{}…",
            prefix
                .chars()
                .take(max_chars.saturating_sub(1))
                .collect::<String>()
        )
    } else {
        prefix
    }
}

fn escape_xml(output: &mut String, text: &str) {
    for character in text.chars() {
        match character {
            '&' => output.push_str("&amp;"),
            '<' => output.push_str("&lt;"),
            '>' => output.push_str("&gt;"),
            '"' => output.push_str("&quot;"),
            '\'' => output.push_str("&apos;"),
            _ if character.is_control() && character != '\n' && character != '\t' => {}
            _ => output.push(character),
        }
    }
}

fn wrap_label(label: &str, max_chars: usize) -> Vec<String> {
    let mut lines = Vec::new();
    let mut line = String::new();
    for word in label.split_whitespace() {
        if !line.is_empty() && line.chars().count() + 1 + word.chars().count() > max_chars {
            lines.push(std::mem::take(&mut line));
        }
        if !line.is_empty() {
            line.push(' ');
        }
        for character in word.chars() {
            if line.chars().count() >= max_chars {
                lines.push(std::mem::take(&mut line));
            }
            line.push(character);
        }
    }
    if !line.is_empty() || lines.is_empty() {
        lines.push(line);
    }
    lines
}

fn format_qty(value: f64) -> String {
    if value.fract() == 0.0 {
        format!("{value:.0}")
    } else {
        format!("{value}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const YAML: &str = "title: Lemon dressing\nyield: 2 servings\nprep: [Set out a bowl]\nnodes:\n  - id: oil\n    qty: 2\n    unit: tbsp\n    name: Olive oil\n  - id: lemon\n    qty: 1\n    unit: tbsp\n    name: Lemon juice\n  - id: whisk\n    op: Whisk together\n    inputs: [oil, lemon]\n  - id: finish\n    op: Taste and serve\n    inputs: [whisk]\n";

    #[test]
    fn yaml_and_json_share_the_same_parser_and_render() {
        let yaml = parse_recipe_grid(YAML).unwrap();
        let json = r#"{"title":"A","yield":"one","nodes":[{"id":"a","name":"Apple","qty":1},{"id":"mix","op":"Mix","inputs":["a"]}]}"#;
        let parsed_json = parse_recipe_grid(json).unwrap();
        assert_eq!(parsed_json.title, "A");
        assert!(render_svg(&yaml).unwrap().contains("Whisk together"));
    }

    #[test]
    fn deterministic_serialization_builder_and_scaling() {
        let doc = parse_recipe_grid(YAML).unwrap();
        assert_eq!(
            serialize_recipe_grid(&doc).unwrap(),
            serialize_recipe_grid(&doc).unwrap()
        );
        let serialized = serialize_recipe_grid(&doc).unwrap();
        let round_trip = parse_recipe_grid(&serialized).unwrap();
        assert_eq!(round_trip.title, doc.title);
        assert_eq!(round_trip.nodes.len(), doc.nodes.len());
        let scaled = scale_recipe_grid(&doc, 0.5).unwrap();
        assert_eq!(scaled.nodes[0].qty, Some(1.0));
        let doubled = scale_recipe_grid(&doc, 2.0).unwrap();
        assert_eq!(doubled.nodes[0].qty, Some(4.0));
        assert_eq!(
            scale_recipe_grid(&doc, 0.0).unwrap_err().message,
            "scale factor must be finite and greater than zero"
        );
        let mut builder = RecipeGridBuilder::new("Toast", "1 serving");
        builder.prep("Heat the pan");
        builder.ingredient("bread", "Bread", Some(1.0), Some("slice".into()));
        builder.operation("toast", "Toast", ["bread"]);
        let built = builder.build().unwrap();
        assert_eq!(built.prep, ["Heat the pan"]);
    }

    #[test]
    fn rejects_invalid_and_ambiguous_graphs() {
        for source in [
            "title: x\nyield: y\nnodes: [{id: a, name: A}, {id: z, op: Mix, inputs: [missing]}]",
            "title: x\nyield: y\nnodes: [{id: a, name: A}, {id: z, op: Mix, inputs: [z]}]",
            "title: x\nyield: y\nnodes: [{id: a, name: A}, {id: b, name: B}, {id: m, op: Mix, inputs: [a, b]}, {id: n, op: Mix, inputs: [a]}]",
            "title: x\nyield: y\nnodes: [{id: a, name: A}, {id: b, name: B}, {id: m, op: Mix, inputs: [a]}]",
            "title: x\nyield: y\nnodes: [{id: a, name: A}, {id: end, op: Serve, inputs: [a]}, {id: c, op: C, inputs: [d]}, {id: d, op: D, inputs: [c]}]",
            "title: x\nyield: y\nnodes: [{id: a, name: A, op: Mix}, {id: b, op: Serve, inputs: [a]}]",
            "title: x\nyield: y\nnodes: [{id: a, name: A}, {id: a, name: B}, {id: end, op: Serve, inputs: [a]}]",
        ] {
            assert!(parse_recipe_grid(source).is_err(), "accepted {source}");
        }
    }

    #[test]
    fn nested_merges_order_leaves_and_split_reused_ingredients() {
        let nested = parse_recipe_grid(
            "title: Bread\nyield: 1 loaf\nnodes:\n  - {id: flour, name: Flour}\n  - {id: water, name: Water}\n  - {id: yeast, name: Yeast}\n  - {id: bloom, op: Bloom yeast, inputs: [water, yeast]}\n  - {id: knead, op: Knead dough, inputs: [flour, bloom]}\n  - {id: bake, op: Bake, inputs: [knead]}\n",
        )
        .unwrap();
        let leaves = ordered_leaves(&nested).unwrap();
        assert_eq!(
            leaves
                .iter()
                .map(|index| nested.nodes[*index].id.as_str())
                .collect::<Vec<_>>(),
            ["flour", "water", "yeast"]
        );

        let split = parse_recipe_grid(
            "title: Brined beans\nyield: 2 servings\nnodes:\n  - {id: beans, name: Beans}\n  - {id: water, name: Water, qty: 1, unit: cup}\n  - {id: salt_brine, name: Salt for brine, qty: 20, unit: g}\n  - {id: brine, op: Make brine, inputs: [water, salt_brine]}\n  - {id: salt_finish, name: Salt to finish, qty: 2, unit: g}\n  - {id: combine, op: Cook and season, inputs: [beans, brine, salt_finish]}\n",
        )
        .unwrap();
        assert_eq!(ordered_leaves(&split).unwrap().len(), 4);
    }

    #[test]
    fn svg_escapes_text_and_cache_survives_reopen() {
        let directory = tempfile::tempdir().unwrap();
        let source = YAML.replace("Lemon dressing", "<script>alert(1)</script>");
        let first = RecipeGridCache::new(directory.path()).unwrap();
        let svg = first.render(&source).unwrap();
        let svg = String::from_utf8(svg).unwrap();
        assert!(svg.contains("&lt;script&gt;"));
        assert!(!svg.contains("<script>"));
        drop(first);
        let second = RecipeGridCache::new(directory.path()).unwrap();
        assert_eq!(second.render(&source).unwrap(), svg.as_bytes());
        assert_eq!(
            second.render(&source.replace('\n', "\r\n")).unwrap(),
            svg.as_bytes()
        );
    }

    #[test]
    fn checked_in_example_is_valid_recipe_data() {
        let note = include_str!("../../../examples/lemon-dressing.md");
        let source = note
            .split_once("```recipe-grid\n")
            .and_then(|(_, rest)| rest.split_once("\n```"))
            .map(|(source, _)| source)
            .unwrap();
        assert!(parse_recipe_grid(source).is_ok());
    }
}
