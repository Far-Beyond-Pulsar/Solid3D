//! Recursive-descent parser for USDA files.
//!
//! Consumes the token stream produced by [`crate::lexer::tokenise`] and
//! builds a [`UsdDoc`](crate::document::UsdDoc).

use crate::document::{
    Attribute, ListOp, Prim, Reference, Relationship, Specifier, StageMeta, UsdDoc, UsdValue,
};
use crate::lexer::{tokenise, Token};
use solid_rs::SolidError;

/// Deepest nesting of prims or values; deeper files are refused rather than
/// overflowing the stack.
const MAX_DEPTH: usize = 128;

// ── Public entry point ────────────────────────────────────────────────────────

/// Parse a USDA source string into a [`UsdDoc`].
pub fn parse(src: &str) -> Result<UsdDoc, SolidError> {
    // The `#usda 1.0` magic line looks like a comment to the lexer.
    let tokens = tokenise(src).map_err(|e| SolidError::parse(format!("USDA lex: {e}")))?;
    let mut p = Parser {
        tokens,
        pos: 0,
        depth: 0,
    };
    p.parse_doc()
}

/// A value as written, before its declared type gives it a meaning.
enum Raw {
    Bool(bool),
    Int(i64),
    Float(f64),
    Str(String),
    Ident(String),
    /// `@asset@`, optionally followed by `<prim>`.
    Asset(String, String),
    Path(String),
    Tuple(Vec<Raw>),
    Array(Vec<Raw>),
    Dict,
    None,
}

struct Parser {
    tokens: Vec<Token>,
    pos: usize,
    depth: usize,
}

impl Parser {
    // ── Token stream helpers ─────────────────────────────────────────────────

    fn peek(&self) -> Option<&Token> {
        self.tokens.get(self.pos)
    }

    fn advance(&mut self) -> Option<Token> {
        let t = self.tokens.get(self.pos).cloned();
        self.pos += 1;
        t
    }

    fn eat(&mut self, tok: &Token) -> bool {
        if self.peek() == Some(tok) {
            self.pos += 1;
            true
        } else {
            false
        }
    }

    fn expect(&mut self, expected: &Token) -> Result<(), SolidError> {
        match self.advance() {
            Some(t) if t == *expected => Ok(()),
            Some(t) => Err(SolidError::parse(format!(
                "expected {expected:?}, got {t:?}"
            ))),
            None => Err(SolidError::parse("unexpected end of input")),
        }
    }

    fn expect_ident(&mut self) -> Result<String, SolidError> {
        match self.advance() {
            Some(Token::Ident(s)) => Ok(s),
            t => Err(SolidError::parse(format!("expected identifier, got {t:?}"))),
        }
    }

    fn expect_string(&mut self) -> Result<String, SolidError> {
        match self.advance() {
            Some(Token::StringLit(s)) => Ok(s),
            t => Err(SolidError::parse(format!("expected string, got {t:?}"))),
        }
    }

    fn enter(&mut self) -> Result<(), SolidError> {
        self.depth += 1;
        if self.depth > MAX_DEPTH {
            return Err(SolidError::parse(format!(
                "USDA nests deeper than {MAX_DEPTH} levels"
            )));
        }
        Ok(())
    }

    /// Skips a bracketed block; the current token is `open`.
    fn skip_brackets(&mut self, open: &Token, close: &Token) -> Result<(), SolidError> {
        let mut depth = 0usize;
        while let Some(t) = self.advance() {
            if t == *open {
                depth += 1;
            } else if t == *close {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    return Ok(());
                }
            }
        }
        Err(SolidError::parse(format!("unclosed {open:?}")))
    }

    // ── Document ─────────────────────────────────────────────────────────────

    fn parse_doc(&mut self) -> Result<UsdDoc, SolidError> {
        let mut doc = UsdDoc::new();

        if self.peek() == Some(&Token::LParen) {
            doc.meta = self.parse_stage_meta()?;
        }

        while self.pos < self.tokens.len() {
            match self.peek() {
                Some(Token::Def | Token::Over | Token::Class) => {
                    let prim = self.parse_prim()?;
                    doc.root_prims.push(prim);
                }
                // `reorder rootPrims = [...]` and the like.
                Some(Token::LBracket) => self.skip_brackets(&Token::LBracket, &Token::RBracket)?,
                _ => self.pos += 1,
            }
        }

        Ok(doc)
    }

    // ── Metadata blocks ( key = value … ) ────────────────────────────────────

    /// Calls `entry` with the list-op qualifier (empty when none), the key and
    /// the value of every entry of a parenthesised metadata block.
    fn parse_metadata(&mut self, mut entry: impl FnMut(&str, &str, Raw)) -> Result<(), SolidError> {
        self.expect(&Token::LParen)?;
        loop {
            match self.advance() {
                Some(Token::RParen) => return Ok(()),
                // A bare string is a comment on the object.
                Some(Token::StringLit(_)) => continue,
                Some(Token::Ident(first)) => {
                    let (op, key) = if matches!(
                        first.as_str(),
                        "prepend" | "append" | "add" | "delete" | "reorder"
                    ) {
                        (first, self.expect_ident()?)
                    } else {
                        (String::new(), first)
                    };
                    self.expect(&Token::Equals)?;
                    let value = self.parse_raw()?;
                    entry(&op, &key, value);
                }
                t => return Err(SolidError::parse(format!("metadata key: got {t:?}"))),
            }
        }
    }

    fn parse_stage_meta(&mut self) -> Result<StageMeta, SolidError> {
        let mut meta = StageMeta::default();
        self.parse_metadata(|_, key, value| match key {
            "upAxis" => meta.up_axis = raw_string(&value),
            "defaultPrim" => meta.default_prim = raw_string(&value),
            "doc" => meta.doc = raw_string(&value),
            "metersPerUnit" => meta.meters_per_unit = raw_number(&value),
            "timeCodesPerSecond" => meta.time_codes_per_second = raw_number(&value),
            "framesPerSecond" => {
                meta.time_codes_per_second = meta.time_codes_per_second.or(raw_number(&value))
            }
            "subLayers" => {
                meta.sub_layers = raw_items(value)
                    .into_iter()
                    .filter_map(|v| match v {
                        Raw::Asset(a, _) => Some(a),
                        _ => None,
                    })
                    .collect();
            }
            _ => {}
        })?;
        Ok(meta)
    }

    // ── Prim ─────────────────────────────────────────────────────────────────

    fn parse_prim(&mut self) -> Result<Prim, SolidError> {
        self.enter()?;
        let specifier = match self.advance() {
            Some(Token::Def) => Specifier::Def,
            Some(Token::Over) => Specifier::Over,
            Some(Token::Class) => Specifier::Class,
            t => return Err(SolidError::parse(format!("expected a prim, got {t:?}"))),
        };

        // `def Xform "Name"` or `def "Name"`.
        let type_name = match self.peek() {
            Some(Token::Ident(_)) => self.expect_ident()?,
            _ => String::new(),
        };
        let name = self.expect_string()?;
        let mut prim = Prim::new(specifier, type_name, name);

        if self.peek() == Some(&Token::LParen) {
            let meta = &mut prim.composition;
            self.parse_metadata(|op, key, value| match key {
                "references" => set_list(&mut meta.references, op, value, raw_reference),
                "payload" => set_list(&mut meta.payloads, op, value, raw_reference),
                "inherits" => set_list(&mut meta.inherits, op, value, |v| match v {
                    Raw::Path(p) => Some(p),
                    _ => None,
                }),
                "active" => meta.active = raw_bool(&value),
                "instanceable" => meta.instanceable = raw_bool(&value),
                "variantSets" | "specializes" => meta.unsupported.push(key.to_string()),
                _ => {}
            })?;
        }

        self.expect(&Token::LBrace)?;
        loop {
            match self.peek() {
                Some(Token::RBrace) => {
                    self.pos += 1;
                    break;
                }
                None => return Err(SolidError::parse("unclosed prim")),
                _ => self.parse_prim_body_item(&mut prim)?,
            }
        }
        self.depth -= 1;
        Ok(prim)
    }

    fn parse_prim_body_item(&mut self, prim: &mut Prim) -> Result<(), SolidError> {
        if matches!(self.peek(), Some(Token::Def | Token::Over | Token::Class)) {
            let child = self.parse_prim()?;
            prim.children.push(child);
            return Ok(());
        }

        let mut uniform = false;
        let type_name = loop {
            match self.advance() {
                Some(Token::Ident(word)) => match word.as_str() {
                    "custom" | "prepend" | "append" | "add" | "varying" | "config" => {}
                    // Edits to weaker opinions that the loader does not apply.
                    "delete" | "reorder" => return self.skip_property(),
                    "uniform" => uniform = true,
                    "variantSet" => {
                        self.expect_string()?;
                        self.expect(&Token::Equals)?;
                        if !prim
                            .composition
                            .unsupported
                            .iter()
                            .any(|u| u == "variantSets")
                        {
                            prim.composition.unsupported.push("variantSets".into());
                        }
                        return self.skip_brackets(&Token::LBrace, &Token::RBrace);
                    }
                    _ => break word,
                },
                // Unknown token: step over it.
                _ => return Ok(()),
            }
        };

        if type_name == "rel" {
            let name = self.expect_ident()?;
            let mut targets = Vec::new();
            if self.eat(&Token::Equals) {
                for item in raw_items(self.parse_raw()?) {
                    if let Raw::Path(p) = item {
                        targets.push(p);
                    }
                }
            }
            self.skip_optional_metadata()?;
            prim.relationships.push(Relationship::new(name, targets));
            return Ok(());
        }

        let mut name = self.expect_ident()?;
        let mut suffix = String::new();
        if self.eat(&Token::Dot) {
            suffix = self.expect_ident()?;
        }
        let mut value = None;
        let mut interpolation = None;
        let mut element_size = None;
        let mut samples = Vec::new();
        if self.eat(&Token::Equals) {
            match suffix.as_str() {
                "timeSamples" => {
                    let keep = crate::document::is_sampled(&name);
                    value = self.parse_time_samples(&type_name, keep.then_some(&mut samples))?;
                }
                "connect" => {
                    // Kept as `name.connect`, a relationship to the source.
                    let targets = raw_items(self.parse_raw()?)
                        .into_iter()
                        .filter_map(|v| match v {
                            Raw::Path(p) => Some(p),
                            _ => None,
                        })
                        .collect();
                    name.push_str(".connect");
                    prim.relationships.push(Relationship::new(name, targets));
                    return self.skip_optional_metadata();
                }
                _ => {
                    let raw = self.parse_raw()?;
                    value = typed_value(&type_name, raw);
                }
            }
        }
        if self.peek() == Some(&Token::LParen) {
            self.parse_metadata(|_, key, v| {
                if key == "interpolation" {
                    interpolation = raw_string(&v);
                } else if key == "elementSize" {
                    element_size = raw_number(&v);
                }
            })?;
        }
        if let Some(mode) = interpolation {
            prim.attributes.push(Attribute::new(
                format!("{name}:interpolation"),
                "token",
                UsdValue::Token(mode),
            ));
        }

        if let Some(size) = element_size {
            prim.attributes.push(Attribute::new(
                format!("{name}:elementSize"),
                "int",
                UsdValue::Int(size as i64),
            ));
        }

        // `x.timeSamples` fills in `x`; a default wins over it.
        if let Some(existing) = prim.attributes.iter_mut().find(|a| a.name == name) {
            if !samples.is_empty() {
                existing.samples = samples;
            }
            if (suffix.is_empty() && value.is_some()) || existing.value.is_none() {
                existing.value = value;
            }
            return Ok(());
        }
        prim.attributes.push(Attribute {
            name,
            type_name,
            value,
            uniform,
            samples,
        });
        Ok(())
    }

    fn skip_property(&mut self) -> Result<(), SolidError> {
        while let Some(t) = self.peek() {
            match t {
                Token::Equals => {
                    self.pos += 1;
                    self.parse_raw()?;
                    return self.skip_optional_metadata();
                }
                Token::RBrace | Token::Def | Token::Over | Token::Class => break,
                _ => self.pos += 1,
            }
        }
        Ok(())
    }

    fn skip_optional_metadata(&mut self) -> Result<(), SolidError> {
        if self.peek() == Some(&Token::LParen) {
            self.skip_brackets(&Token::LParen, &Token::RParen)?;
        }
        Ok(())
    }

    /// `{ time: value, ... }`: the first sample.
    /// The first sample, and with `all` every sample in time order.
    fn parse_time_samples(
        &mut self,
        type_name: &str,
        mut all: Option<&mut Vec<(f64, UsdValue)>>,
    ) -> Result<Option<UsdValue>, SolidError> {
        self.expect(&Token::LBrace)?;
        let mut first = None;
        loop {
            match self.advance() {
                Some(Token::RBrace) => {
                    if let Some(all) = all {
                        all.sort_by(|a, b| a.0.total_cmp(&b.0));
                    }
                    return Ok(first);
                }
                Some(Token::Comma) => {}
                Some(time @ (Token::Int(_) | Token::Float(_))) => {
                    let time = match time {
                        Token::Int(i) => i as f64,
                        Token::Float(f) => f,
                        _ => unreachable!(),
                    };
                    self.expect(&Token::Colon)?;
                    let raw = self.parse_raw()?;
                    if let Some(all) = all.as_deref_mut() {
                        if let Some(value) = typed_value(type_name, raw) {
                            if first.is_none() {
                                first = Some(value.clone());
                            }
                            all.push((time, value));
                        }
                    } else if first.is_none() {
                        first = typed_value(type_name, raw);
                    }
                }
                t => return Err(SolidError::parse(format!("time sample: got {t:?}"))),
            }
        }
    }

    // ── Values ───────────────────────────────────────────────────────────────

    fn parse_raw(&mut self) -> Result<Raw, SolidError> {
        Ok(match self.peek() {
            Some(Token::LBrace) => {
                self.skip_brackets(&Token::LBrace, &Token::RBrace)?;
                Raw::Dict
            }
            Some(Token::LParen) => Raw::Tuple(self.parse_list(&Token::RParen)?),
            Some(Token::LBracket) => Raw::Array(self.parse_list(&Token::RBracket)?),
            _ => match self.advance() {
                Some(Token::Bool(b)) => Raw::Bool(b),
                Some(Token::None) => Raw::None,
                Some(Token::Int(i)) => Raw::Int(i),
                Some(Token::Float(f)) => Raw::Float(f),
                Some(Token::StringLit(s)) => Raw::Str(s),
                Some(Token::Ident(s)) => Raw::Ident(s),
                Some(Token::SdfPath(s)) => Raw::Path(s),
                Some(Token::AssetPath(asset)) => {
                    let mut prim = String::new();
                    if let Some(Token::SdfPath(p)) = self.peek().cloned() {
                        self.pos += 1;
                        prim = p;
                    }
                    // A layer offset `(offset = …)` only affects time.
                    self.skip_optional_metadata()?;
                    Raw::Asset(asset, prim)
                }
                t => return Err(SolidError::parse(format!("expected value, got {t:?}"))),
            },
        })
    }

    /// The items of a tuple or array; the current token opens it.
    fn parse_list(&mut self, close: &Token) -> Result<Vec<Raw>, SolidError> {
        self.enter()?;
        self.pos += 1;
        let mut items = Vec::new();
        loop {
            if self.eat(close) {
                break;
            }
            if self.eat(&Token::Comma) {
                continue;
            }
            items.push(self.parse_raw()?);
        }
        self.depth -= 1;
        Ok(items)
    }
}

// ── Raw value interpretation ─────────────────────────────────────────────────

fn raw_string(v: &Raw) -> Option<String> {
    match v {
        Raw::Str(s) | Raw::Ident(s) => Some(s.clone()),
        _ => None,
    }
}

fn raw_number(v: &Raw) -> Option<f64> {
    match v {
        Raw::Float(f) => Some(*f),
        Raw::Int(i) => Some(*i as f64),
        Raw::Bool(b) => Some(f64::from(u8::from(*b))),
        _ => None,
    }
}

fn raw_bool(v: &Raw) -> Option<bool> {
    match v {
        Raw::Bool(b) => Some(*b),
        Raw::Int(i) => Some(*i != 0),
        _ => None,
    }
}

/// A list written either as `[a, b]` or as a single item.
fn raw_items(v: Raw) -> Vec<Raw> {
    match v {
        Raw::Array(items) => items,
        Raw::None => Vec::new(),
        other => vec![other],
    }
}

fn raw_reference(v: Raw) -> Option<Reference> {
    match v {
        Raw::Asset(asset, prim_path) => Some(Reference { asset, prim_path }),
        Raw::Path(prim_path) => Some(Reference {
            asset: String::new(),
            prim_path,
        }),
        _ => None,
    }
}

fn set_list<T>(list: &mut ListOp<T>, op: &str, value: Raw, item: impl Fn(Raw) -> Option<T>) {
    let items: Vec<T> = raw_items(value).into_iter().filter_map(item).collect();
    match op {
        "prepend" => list.prepended.extend(items),
        "append" | "add" => list.appended.extend(items),
        "delete" => list.deleted.extend(items),
        "reorder" => {}
        _ => list.explicit = Some(items),
    }
}

/// The components of a tuple of numbers, `N` long.
fn tuple<const N: usize>(v: &Raw) -> Option<[f64; N]> {
    let Raw::Tuple(items) = v else {
        return None;
    };
    if items.len() != N {
        return None;
    }
    let mut out = [0.0; N];
    for (o, i) in out.iter_mut().zip(items) {
        *o = raw_number(i)?;
    }
    Some(out)
}

/// USDA writes quaternions `(w, x, y, z)`; documents hold `x, y, z, w`.
fn quat(q: [f64; 4]) -> [f64; 4] {
    [q[1], q[2], q[3], q[0]]
}

fn typed_value(type_name: &str, raw: Raw) -> Option<UsdValue> {
    let is_quat = type_name.starts_with("quat");
    Some(match raw {
        Raw::None => UsdValue::Blocked,
        Raw::Bool(b) => UsdValue::Bool(b),
        Raw::Int(i) => UsdValue::Int(i),
        Raw::Float(f) => UsdValue::Float(f),
        Raw::Str(s) if type_name == "token" => UsdValue::Token(s),
        Raw::Str(s) => UsdValue::String(s),
        Raw::Ident(s) => UsdValue::Token(s),
        Raw::Asset(a, _) => UsdValue::Asset(a),
        Raw::Path(p) => UsdValue::String(p),
        Raw::Dict => return None,
        Raw::Tuple(items) => {
            let raw = Raw::Tuple(items);
            if let Some(v) = tuple::<2>(&raw) {
                UsdValue::Vec2f(v)
            } else if let Some(v) = tuple::<3>(&raw) {
                UsdValue::Vec3f(v)
            } else if let Some(v) = tuple::<4>(&raw) {
                UsdValue::Vec4f(if is_quat { quat(v) } else { v })
            } else if let Raw::Tuple(rows) = &raw {
                // matrix4d: four rows of four.
                if rows.len() != 4 {
                    return None;
                }
                let mut m = [[0.0; 4]; 4];
                for (out, row) in m.iter_mut().zip(rows) {
                    *out = tuple::<4>(row)?;
                }
                UsdValue::Matrix4d(m)
            } else {
                return None;
            }
        }
        Raw::Array(items) => return typed_array(type_name, items),
    })
}

fn typed_array(type_name: &str, items: Vec<Raw>) -> Option<UsdValue> {
    let element = type_name.trim_end_matches("[]");
    let is_int = matches!(
        element,
        "int" | "int64" | "uint" | "uint64" | "uchar" | "bool"
    );
    let is_float = matches!(element, "float" | "double" | "half" | "timecode");
    if element == "matrix4d" {
        let matrices = items
            .into_iter()
            .map(|item| match typed_value("matrix4d", item)? {
                UsdValue::Matrix4d(m) => Some(m),
                _ => None,
            });
        return matrices.collect::<Option<_>>().map(UsdValue::Matrix4dArray);
    }
    Some(match items.first() {
        None if is_int => UsdValue::IntArray(Vec::new()),
        None if is_float => UsdValue::FloatArray(Vec::new()),
        None if element == "token" => UsdValue::TokenArray(Vec::new()),
        None => UsdValue::Vec3fArray(Vec::new()),
        Some(Raw::Tuple(first)) => match first.len() {
            2 => UsdValue::Vec2fArray(items.iter().map(tuple::<2>).collect::<Option<_>>()?),
            3 => UsdValue::Vec3fArray(items.iter().map(tuple::<3>).collect::<Option<_>>()?),
            4 => {
                let is_quat = element.starts_with("quat");
                UsdValue::Vec4fArray(
                    items
                        .iter()
                        .map(|i| tuple::<4>(i).map(|v| if is_quat { quat(v) } else { v }))
                        .collect::<Option<_>>()?,
                )
            }
            _ => return None,
        },
        Some(Raw::Str(_) | Raw::Ident(_)) => {
            let strings = items.iter().map(raw_string).collect::<Option<Vec<_>>>()?;
            if element == "string" {
                UsdValue::StringArray(strings)
            } else {
                UsdValue::TokenArray(strings)
            }
        }
        Some(Raw::Int(_) | Raw::Bool(_)) if !is_float => UsdValue::IntArray(
            items
                .iter()
                .map(|i| match i {
                    Raw::Int(v) => Some(*v),
                    Raw::Float(v) => Some(*v as i64),
                    Raw::Bool(v) => Some(i64::from(*v)),
                    _ => None,
                })
                .collect::<Option<_>>()?,
        ),
        Some(_) => UsdValue::FloatArray(items.iter().map(raw_number).collect::<Option<_>>()?),
    })
}

// ── Tests ─────────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;

    const SIMPLE_USDA: &str = r#"#usda 1.0
(
    upAxis = "Y"
    metersPerUnit = 0.01
    defaultPrim = "World"
)

def Xform "World" {
    def Mesh "Cube" {
        point3f[] points = [(0, 0, 0), (1, 0, 0), (1, 1, 0)]
        int[] faceVertexCounts = [3]
        int[] faceVertexIndices = [0, 1, 2]
        uniform token subdivisionScheme = "none"
    }
}
"#;

    #[test]
    fn parse_stage_meta() {
        let doc = parse(SIMPLE_USDA).unwrap();
        assert_eq!(doc.meta.up_axis.as_deref(), Some("Y"));
        assert!((doc.meta.meters_per_unit.unwrap() - 0.01).abs() < 1e-9);
        assert_eq!(doc.meta.default_prim.as_deref(), Some("World"));
    }

    #[test]
    fn parse_mesh_prim() {
        let doc = parse(SIMPLE_USDA).unwrap();
        let world = doc.root_prim("World").unwrap();
        assert_eq!(world.type_name, "Xform");
        let cube = world.children.iter().find(|c| c.name == "Cube").unwrap();
        assert_eq!(cube.type_name, "Mesh");

        let pts = cube.attr("points").unwrap();
        if let Some(UsdValue::Vec3fArray(pts)) = &pts.value {
            assert_eq!(pts.len(), 3);
        } else {
            panic!("points should be Vec3fArray");
        }
    }

    #[test]
    fn parse_composition_metadata_and_typed_values() {
        let doc = parse(
            r#"#usda 1.0
( subLayers = [@a.usda@ (offset = 2)] )
def Xform "A" (
    prepend references = [@b.usda@</B>, </C>]
    payload = @p.usdc@
    instanceable = true
    customData = { dictionary d = { string s = "}" } }
)
{
    quatf[] orientations = [(1, 0, 0, 0)]
    matrix4d xformOp:transform = ( (1,0,0,0), (0,1,0,0), (0,0,1,0), (5,6,7,1) )
    float3 xformOp:translate.timeSamples = { 1: (1, 2, 3), 2: (4, 5, 6) }
    rel prototypes = [</A/X>, </A/Y>]
}
"#,
        )
        .unwrap();
        assert_eq!(doc.meta.sub_layers, ["a.usda"]);
        let a = doc.root_prim("A").unwrap();
        assert_eq!(a.composition.references.prepended.len(), 2);
        assert_eq!(a.composition.references.prepended[0].prim_path, "/B");
        assert_eq!(
            a.composition.payloads.explicit.as_ref().unwrap()[0].asset,
            "p.usdc"
        );
        assert_eq!(a.composition.instanceable, Some(true));
        assert_eq!(
            a.attr("orientations").unwrap().value,
            Some(UsdValue::Vec4fArray(vec![[0.0, 0.0, 0.0, 1.0]]))
        );
        assert!(matches!(
            a.attr("xformOp:transform").unwrap().value,
            Some(UsdValue::Matrix4d(m)) if m[3] == [5.0, 6.0, 7.0, 1.0]
        ));
        assert_eq!(
            a.attr("xformOp:translate").unwrap().value,
            Some(UsdValue::Vec3f([1.0, 2.0, 3.0]))
        );
        assert_eq!(a.rel("prototypes").unwrap().targets, ["/A/X", "/A/Y"]);
    }

    #[test]
    fn hostile_nesting_is_refused() {
        let src = format!("def \"A\" {{ int[] a = {} }}", "[".repeat(100_000));
        assert!(parse(&src).is_err());
        let src = "def \"A\" {".repeat(100_000);
        assert!(parse(&src).is_err());
    }
}
