//! LaTeX math (`$x^2$`, `$$\sum_i a_i$$`) turned into readable Unicode
//! text: Greek letters and symbols, super- and subscripts, fractions and
//! roots. Not a typesetter, but formulas read naturally in a preview.

/// Converts LaTeX math to Unicode text.
pub fn to_unicode(latex: &str) -> String {
    let chars: Vec<char> = latex.chars().collect();
    let mut p = Parser { chars, at: 0 };
    let out = p.sequence(None);
    tidy(&out)
}

struct Parser {
    chars: Vec<char>,
    at: usize,
}

impl Parser {
    fn peek(&self) -> Option<char> {
        self.chars.get(self.at).copied()
    }

    fn next(&mut self) -> Option<char> {
        let c = self.peek()?;
        self.at += 1;
        Some(c)
    }

    /// Converts until `close` (or the end).
    fn sequence(&mut self, close: Option<char>) -> String {
        let mut out = String::new();
        while let Some(c) = self.peek() {
            if Some(c) == close {
                self.at += 1;
                break;
            }
            self.at += 1;
            match c {
                '\\' => out.push_str(&self.command()),
                '{' => out.push_str(&self.sequence(Some('}'))),
                '^' => out.push_str(&script(&self.argument(), true)),
                '_' => out.push_str(&script(&self.argument(), false)),
                '~' => out.push(' '),
                '&' => out.push_str("  "),
                c => out.push(c),
            }
        }
        out
    }

    /// One argument: a `{group}`, a command, or a single character.
    fn argument(&mut self) -> String {
        while self.peek() == Some(' ') {
            self.at += 1;
        }
        match self.next() {
            Some('{') => self.sequence(Some('}')),
            Some('\\') => self.command(),
            Some(c) => c.to_string(),
            None => String::new(),
        }
    }

    /// The command after a backslash.
    fn command(&mut self) -> String {
        let mut name = String::new();
        while let Some(c) = self.peek().filter(char::is_ascii_alphabetic) {
            name.push(c);
            self.at += 1;
        }
        if name.is_empty() {
            // \, \; \! \{ \} \\ and friends.
            return match self.next() {
                Some(',' | ';' | ':' | ' ') => " ".to_owned(),
                Some('!') => String::new(),
                Some('\\') => "\n".to_owned(),
                Some(c) => c.to_string(),
                None => String::new(),
            };
        }
        match name.as_str() {
            "frac" | "dfrac" | "tfrac" => {
                let (top, bottom) = (self.argument(), self.argument());
                fraction(&top, &bottom)
            }
            "sqrt" => {
                let degree = if self.peek() == Some('[') {
                    self.at += 1;
                    self.sequence(Some(']'))
                } else {
                    String::new()
                };
                let body = self.argument();
                let root = match degree.as_str() {
                    "" => "√",
                    "3" => "∛",
                    "4" => "∜",
                    _ => return format!("{}√{}", script(&degree, true), group(&body)),
                };
                format!("{root}{}", group(&body))
            }
            "text" | "mathrm" | "textrm" | "mathit" | "textit" | "mathbf" | "textbf"
            | "operatorname" | "mbox" | "boldsymbol" => self.argument(),
            "mathbb" => self.argument().chars().map(double_struck).collect(),
            "mathcal" => self.argument().chars().map(script_letter).collect(),
            "left" | "right" | "big" | "Big" | "bigg" | "Bigg" | "displaystyle" | "limits"
            | "nolimits" => String::new(),
            "begin" | "end" => {
                self.argument(); // environment name
                String::new()
            }
            // Combining accents don't draw in the UI fonts: keep the letter.
            "overline" | "bar" | "hat" | "widehat" | "dot" | "tilde" | "widetilde" => {
                self.argument()
            }
            "vec" => format!("{}\u{2192}", self.argument()),
            "quad" => "  ".to_owned(),
            "qquad" => "    ".to_owned(),
            other => symbol(other).map_or_else(|| format!("\\{other}"), str::to_owned),
        }
    }
}

/// Wraps multi-character text in parentheses.
fn group(text: &str) -> String {
    if text.chars().count() <= 1 {
        text.to_owned()
    } else {
        format!("({text})")
    }
}

fn fraction(top: &str, bottom: &str) -> String {
    let vulgar = match (top, bottom) {
        ("1", "2") => Some("½"),
        ("1", "3") => Some("⅓"),
        ("2", "3") => Some("⅔"),
        ("1", "4") => Some("¼"),
        ("3", "4") => Some("¾"),
        _ => None,
    };
    if let Some(v) = vulgar {
        return v.to_owned();
    }
    let simple = |s: &str| s.chars().all(|c| c.is_alphanumeric());
    if simple(top) && simple(bottom) {
        format!("{top}⁄{bottom}")
    } else {
        format!("{}/{}", group(top), group(bottom))
    }
}

/// Super- or subscript form of `text`, when every character has one (the
/// digits and `+ - = ( )`: letters have forms too, but the bundled fonts
/// don't draw them); else `^(text)` / `_(text)`.
fn script(text: &str, sup: bool) -> String {
    let map = |c: char| if sup { superscript(c) } else { subscript(c) };
    let mapped: Option<String> = text.chars().map(map).collect();
    match mapped {
        Some(s) if !s.is_empty() => s,
        _ => format!("{}{}", if sup { '^' } else { '_' }, group(text)),
    }
}

fn superscript(c: char) -> Option<char> {
    Some(match c {
        '0' => '⁰',
        '1' => '¹',
        '2' => '²',
        '3' => '³',
        '4' => '⁴',
        '5' => '⁵',
        '6' => '⁶',
        '7' => '⁷',
        '8' => '⁸',
        '9' => '⁹',
        '+' => '⁺',
        '-' | '−' => '⁻',
        '=' => '⁼',
        '(' => '⁽',
        ')' => '⁾',
        '′' | '\'' => '′',
        '∗' | '*' => '*',
        _ => return None,
    })
}

fn subscript(c: char) -> Option<char> {
    Some(match c {
        '0' => '₀',
        '1' => '₁',
        '2' => '₂',
        '3' => '₃',
        '4' => '₄',
        '5' => '₅',
        '6' => '₆',
        '7' => '₇',
        '8' => '₈',
        '9' => '₉',
        '+' => '₊',
        '-' | '−' => '₋',
        '=' => '₌',
        '(' => '₍',
        ')' => '₎',
        _ => return None,
    })
}

fn double_struck(c: char) -> char {
    match c {
        'R' => 'ℝ',
        'N' => 'ℕ',
        'Z' => 'ℤ',
        'Q' => 'ℚ',
        'C' => 'ℂ',
        'P' => 'ℙ',
        'H' => 'ℍ',
        c => c,
    }
}

fn script_letter(c: char) -> char {
    match c {
        'L' => 'ℒ',
        'H' => 'ℋ',
        'F' => 'ℱ',
        'E' => 'ℰ',
        'B' => 'ℬ',
        'M' => 'ℳ',
        'O' => '𝒪',
        c => c,
    }
}

fn symbol(name: &str) -> Option<&'static str> {
    Some(match name {
        "alpha" => "α",
        "beta" => "β",
        "gamma" => "γ",
        "delta" => "δ",
        "epsilon" | "varepsilon" => "ε",
        "zeta" => "ζ",
        "eta" => "η",
        "theta" | "vartheta" => "θ",
        "iota" => "ι",
        "kappa" => "κ",
        "lambda" => "λ",
        "mu" => "μ",
        "nu" => "ν",
        "xi" => "ξ",
        "pi" => "π",
        "rho" | "varrho" => "ρ",
        "sigma" => "σ",
        "tau" => "τ",
        "upsilon" => "υ",
        "phi" | "varphi" => "φ",
        "chi" => "χ",
        "psi" => "ψ",
        "omega" => "ω",
        "Gamma" => "Γ",
        "Delta" => "Δ",
        "Theta" => "Θ",
        "Lambda" => "Λ",
        "Xi" => "Ξ",
        "Pi" => "Π",
        "Sigma" => "Σ",
        "Phi" => "Φ",
        "Psi" => "Ψ",
        "Omega" => "Ω",
        "sum" => "∑",
        "prod" => "∏",
        "int" => "∫",
        "iint" => "∬",
        "oint" => "∮",
        "infty" => "∞",
        "partial" => "∂",
        "nabla" => "∇",
        "pm" => "±",
        "mp" => "∓",
        "times" => "×",
        "div" => "÷",
        "cdot" => "·",
        "cdots" | "ldots" | "dots" => "…",
        "le" | "leq" => "≤",
        "ge" | "geq" => "≥",
        "ne" | "neq" => "≠",
        "approx" => "≈",
        "equiv" => "≡",
        "sim" => "∼",
        "propto" => "∝",
        "to" | "rightarrow" => "→",
        "leftarrow" | "gets" => "←",
        "Rightarrow" | "implies" => "⇒",
        "Leftarrow" => "⇐",
        "Leftrightarrow" | "iff" => "⇔",
        "mapsto" => "↦",
        "in" => "∈",
        "notin" => "∉",
        "subset" => "⊂",
        "subseteq" => "⊆",
        "supset" => "⊃",
        "cup" => "∪",
        "cap" => "∩",
        "emptyset" | "varnothing" => "∅",
        "forall" => "∀",
        "exists" => "∃",
        "neg" | "lnot" => "¬",
        "land" | "wedge" => "∧",
        "lor" | "vee" => "∨",
        "angle" => "∠",
        "degree" | "circ" => "°",
        "prime" => "′",
        "hbar" => "ℏ",
        "ell" => "ℓ",
        "langle" => "⟨",
        "rangle" => "⟩",
        "lfloor" => "⌊",
        "rfloor" => "⌋",
        "lceil" => "⌈",
        "rceil" => "⌉",
        "mid" => "∣",
        "parallel" => "∥",
        "perp" => "⊥",
        "star" => "⋆",
        "sin" => "sin",
        "cos" => "cos",
        "tan" => "tan",
        "log" => "log",
        "ln" => "ln",
        "exp" => "exp",
        "lim" => "lim",
        "max" => "max",
        "min" => "min",
        "det" => "det",
        _ => return None,
    })
}

/// Collapses runs of spaces left by spacing commands.
fn tidy(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut space = false;
    for c in text.trim().chars() {
        if c == ' ' {
            if !space {
                out.push(' ');
            }
            space = true;
        } else {
            out.push(c);
            space = false;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::to_unicode;

    #[test]
    fn converts_common_math() {
        assert_eq!(to_unicode("x^2 + y_1 + z_i"), "x² + y₁ + z_i");
        assert_eq!(to_unicode(r"\alpha \leq \beta"), "α ≤ β");
        assert_eq!(to_unicode(r"\frac{1}{2}"), "½");
        assert_eq!(to_unicode(r"\frac{a+b}{c}"), "(a+b)/c");
        assert_eq!(to_unicode(r"\sqrt{x^2+1}"), "√(x²+1)");
        assert_eq!(to_unicode(r"\sum_{k=1}^{10} k"), "∑_(k=1)¹⁰ k");
        assert_eq!(to_unicode(r"x_{n+1} = x_n^2"), "x_(n+1) = x_n²");
        assert_eq!(to_unicode(r"e^{i\pi} + 1 = 0"), "e^(iπ) + 1 = 0");
        assert_eq!(to_unicode(r"x \in \mathbb{R}"), "x ∈ ℝ");
        assert_eq!(to_unicode(r"\text{area} = \pi r^2"), "area = π r²");
        assert_eq!(to_unicode(r"\left( a \right)"), "( a )");
        assert_eq!(to_unicode(r"\unknown"), r"\unknown");
    }
}
