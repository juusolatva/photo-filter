//! The `.cube` parser.
use super::{
    CubeError, CubeLut, LUT_MAX_SIZE, LUT_MIN_SIZE, LutDomain, LutHeader, MAX_CUBE_BYTES,
    MAX_LINE_BYTES, MAX_LUT_VALUE, node_count, sanitize_title,
};
use half::f16;

/// Parse a `.cube` file. Pure: no I/O. See `docs/pointwise.md` for the grammar.
pub fn parse_cube(bytes: &[u8]) -> Result<CubeLut, CubeError> {
    if bytes.len() > MAX_CUBE_BYTES {
        return Err(CubeError::TooLarge);
    }
    let bytes = bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(bytes);
    // Meaningful lines are ASCII; stray bytes only degrade titles or fail numbers.
    let text = String::from_utf8_lossy(bytes);
    let mut parser = CubeParser::default();
    for (index, raw) in text.split('\n').enumerate() {
        parser.line(index + 1, raw)?;
    }
    parser.finish()
}

#[derive(Default)]
struct CubeParser {
    size: usize,
    title: Option<String>,
    domain_min: Option<[f32; 3]>,
    domain_max: Option<[f32; 3]>,
    input_range: bool,
    domain_line: usize,
    texels: Vec<u16>,
    rows: usize,
    last_data_line: usize,
}
fn truncated(name: &str) -> String {
    name.chars().take(32).collect()
}
fn parse_value(token: &str, line: usize) -> Result<f32, CubeError> {
    let first = token.as_bytes()[0];
    if !(first.is_ascii_digit() || matches!(first, b'+' | b'-' | b'.')) {
        return Err(CubeError::BadNumber { line });
    }
    let value: f32 = token.parse().map_err(|_| CubeError::BadNumber { line })?;
    if value.is_finite() && value.abs() <= MAX_LUT_VALUE {
        Ok(value)
    } else {
        Err(CubeError::ValueOutOfRange { line })
    }
}
/// One keyword or data line: its 1-based number, the keyword (or what the
/// line is, for error messages) and the text after it.
#[derive(Clone, Copy)]
struct Directive<'a> {
    line: usize,
    name: &'a str,
    rest: &'a str,
}
impl Directive<'_> {
    /// Exactly `N` numbers.
    fn numbers<const N: usize>(self) -> Result<[f32; N], CubeError> {
        let line = self.line;
        let bad = || CubeError::BadArguments {
            line,
            name: truncated(self.name),
            count: N,
        };
        let mut tokens = self.rest.split_ascii_whitespace();
        let mut out = [0.0; N];
        for slot in &mut out {
            *slot = parse_value(tokens.next().ok_or_else(bad)?, line)?;
        }
        if tokens.next().is_some() {
            return Err(bad());
        }
        Ok(out)
    }
    fn duplicate(self) -> CubeError {
        CubeError::DuplicateKeyword {
            line: self.line,
            name: self.name.to_owned(),
        }
    }
}
fn parse_title(rest: &str) -> String {
    let text = match rest.strip_prefix('"') {
        Some(inner) => inner.rfind('"').map_or(inner, |end| &inner[..end]),
        None => rest,
    };
    sanitize_title(text)
}
impl CubeParser {
    fn line(&mut self, line: usize, raw: &str) -> Result<(), CubeError> {
        let text = raw.strip_suffix('\r').unwrap_or(raw);
        if text.contains('\r') {
            return Err(CubeError::LineEndings { line });
        }
        if text.len() > MAX_LINE_BYTES {
            return Err(CubeError::LineTooLong { line });
        }
        let content = text.split('#').next().unwrap_or("");
        if content.chars().any(|c| c.is_control() && c != '\t') {
            return Err(CubeError::ControlCharacter { line });
        }
        let content = content.trim_matches(|c: char| c.is_ascii_whitespace());
        match content.chars().next() {
            None => Ok(()),
            Some(c) if c.is_ascii_alphabetic() || c == '_' => self.keyword(line, content),
            Some(_) => self.data_row(line, content),
        }
    }
    fn keyword(&mut self, line: usize, content: &str) -> Result<(), CubeError> {
        let (name, rest) = content
            .split_once(|c: char| c.is_ascii_whitespace())
            .map_or((content, ""), |(name, rest)| (name, rest.trim()));
        let upper = name.to_ascii_uppercase();
        let known = matches!(
            upper.as_str(),
            "TITLE" | "LUT_3D_SIZE" | "DOMAIN_MIN" | "DOMAIN_MAX" | "LUT_3D_INPUT_RANGE"
        );
        if upper == "LUT_1D_SIZE" {
            return Err(CubeError::Unsupported1D { line });
        }
        if !known {
            return Err(CubeError::UnsupportedKeyword {
                line,
                name: truncated(name),
            });
        }
        if self.rows > 0 {
            return Err(CubeError::HeaderAfterData { line, name: upper });
        }
        let directive = Directive {
            line,
            name: &upper,
            rest,
        };
        match upper.as_str() {
            "TITLE" => self.set_title(directive),
            "LUT_3D_SIZE" => self.set_size(directive),
            "LUT_3D_INPUT_RANGE" => self.set_input_range(directive),
            _ => self.set_domain(directive),
        }
    }
    fn set_title(&mut self, directive: Directive) -> Result<(), CubeError> {
        if self.title.is_some() {
            return Err(directive.duplicate());
        }
        self.title = Some(parse_title(directive.rest));
        Ok(())
    }
    fn set_size(&mut self, directive: Directive) -> Result<(), CubeError> {
        if self.size != 0 {
            return Err(directive.duplicate());
        }
        let rest = directive.rest;
        let bad = CubeError::BadSize {
            line: directive.line,
        };
        if rest.is_empty() || !rest.bytes().all(|b| b.is_ascii_digit()) {
            return Err(bad);
        }
        let size: usize = rest.parse().map_err(|_| bad.clone())?;
        if !(LUT_MIN_SIZE..=LUT_MAX_SIZE).contains(&size) {
            return Err(bad);
        }
        self.size = size;
        // Allocate only after the size is validated.
        self.texels = Vec::with_capacity(3 * node_count(size));
        Ok(())
    }
    fn set_input_range(&mut self, directive: Directive) -> Result<(), CubeError> {
        let line = directive.line;
        if self.input_range {
            return Err(directive.duplicate());
        }
        if self.domain_min.is_some() || self.domain_max.is_some() {
            return Err(CubeError::RangeConflict { line });
        }
        let [lo, hi] = directive.numbers()?;
        self.input_range = true;
        self.domain_min = Some([lo; 3]);
        self.domain_max = Some([hi; 3]);
        self.domain_line = line;
        Ok(())
    }
    fn set_domain(&mut self, directive: Directive) -> Result<(), CubeError> {
        let line = directive.line;
        if self.input_range {
            return Err(CubeError::RangeConflict { line });
        }
        let slot = if directive.name == "DOMAIN_MIN" {
            &mut self.domain_min
        } else {
            &mut self.domain_max
        };
        if slot.is_some() {
            return Err(directive.duplicate());
        }
        *slot = Some(directive.numbers()?);
        self.domain_line = line;
        Ok(())
    }
    fn domain(&self) -> Result<LutDomain, CubeError> {
        let domain = LutDomain {
            min: self.domain_min.unwrap_or(LutDomain::UNIT.min),
            max: self.domain_max.unwrap_or(LutDomain::UNIT.max),
        };
        if domain.is_valid() {
            Ok(domain)
        } else {
            Err(CubeError::Domain {
                line: Some(self.domain_line),
            })
        }
    }
    fn data_row(&mut self, line: usize, content: &str) -> Result<(), CubeError> {
        if self.size == 0 {
            return Err(CubeError::MissingSize);
        }
        if self.rows == 0 {
            self.domain()?;
        }
        if self.rows == node_count(self.size) {
            return Err(CubeError::ExtraData {
                line: self.last_data_line,
            });
        }
        let row = Directive {
            line,
            name: "data row",
            rest: content,
        };
        let rgb: [f32; 3] = row.numbers()?;
        self.texels.extend(rgb.map(|v| f16::from_f32(v).to_bits()));
        self.rows += 1;
        self.last_data_line = line;
        Ok(())
    }
    fn finish(self) -> Result<CubeLut, CubeError> {
        if self.size == 0 {
            return Err(CubeError::MissingSize);
        }
        let domain = self.domain()?;
        let expected = node_count(self.size);
        if self.rows != expected {
            return Err(CubeError::ShortData {
                expected,
                found: self.rows,
            });
        }
        let title = self.title.unwrap_or_default();
        let header = LutHeader {
            size: self.size,
            title: &title,
            domain,
        };
        CubeLut::new(header, self.texels)
    }
}
