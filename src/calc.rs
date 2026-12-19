//! Calcolatrice "a righe" per lo Scratchpad: espressioni, variabili, percentuali, conversioni di unità.

use std::collections::HashMap;

#[derive(Clone, Copy, PartialEq, Debug)]
enum Dim {
    Data,
    Length,
    Mass,
    Time,
    Temp,
}

#[derive(Clone, Copy, Debug)]
struct Unit {
    dim: Dim,
    factor: f64,
    offset: f64,
    name: &'static str,
}

const UNITS: &[(&str, Unit)] = &[
    ("b", Unit { dim: Dim::Data, factor: 1.0, offset: 0.0, name: "B" }),
    ("byte", Unit { dim: Dim::Data, factor: 1.0, offset: 0.0, name: "B" }),
    ("kb", Unit { dim: Dim::Data, factor: 1024.0, offset: 0.0, name: "KB" }),
    ("kib", Unit { dim: Dim::Data, factor: 1024.0, offset: 0.0, name: "KB" }),
    ("mb", Unit { dim: Dim::Data, factor: 1048576.0, offset: 0.0, name: "MB" }),
    ("mib", Unit { dim: Dim::Data, factor: 1048576.0, offset: 0.0, name: "MB" }),
    ("gb", Unit { dim: Dim::Data, factor: 1073741824.0, offset: 0.0, name: "GB" }),
    ("gib", Unit { dim: Dim::Data, factor: 1073741824.0, offset: 0.0, name: "GB" }),
    ("tb", Unit { dim: Dim::Data, factor: 1099511627776.0, offset: 0.0, name: "TB" }),
    ("tib", Unit { dim: Dim::Data, factor: 1099511627776.0, offset: 0.0, name: "TB" }),
    ("mm", Unit { dim: Dim::Length, factor: 0.001, offset: 0.0, name: "mm" }),
    ("cm", Unit { dim: Dim::Length, factor: 0.01, offset: 0.0, name: "cm" }),
    ("m", Unit { dim: Dim::Length, factor: 1.0, offset: 0.0, name: "m" }),
    ("km", Unit { dim: Dim::Length, factor: 1000.0, offset: 0.0, name: "km" }),
    ("inch", Unit { dim: Dim::Length, factor: 0.0254, offset: 0.0, name: "inch" }),
    ("ft", Unit { dim: Dim::Length, factor: 0.3048, offset: 0.0, name: "ft" }),
    ("yd", Unit { dim: Dim::Length, factor: 0.9144, offset: 0.0, name: "yd" }),
    ("mi", Unit { dim: Dim::Length, factor: 1609.344, offset: 0.0, name: "mi" }),
    ("mg", Unit { dim: Dim::Mass, factor: 1e-6, offset: 0.0, name: "mg" }),
    ("g", Unit { dim: Dim::Mass, factor: 0.001, offset: 0.0, name: "g" }),
    ("kg", Unit { dim: Dim::Mass, factor: 1.0, offset: 0.0, name: "kg" }),
    ("t", Unit { dim: Dim::Mass, factor: 1000.0, offset: 0.0, name: "t" }),
    ("lb", Unit { dim: Dim::Mass, factor: 0.45359237, offset: 0.0, name: "lb" }),
    ("oz", Unit { dim: Dim::Mass, factor: 0.028349523125, offset: 0.0, name: "oz" }),
    ("ms", Unit { dim: Dim::Time, factor: 0.001, offset: 0.0, name: "ms" }),
    ("s", Unit { dim: Dim::Time, factor: 1.0, offset: 0.0, name: "s" }),
    ("min", Unit { dim: Dim::Time, factor: 60.0, offset: 0.0, name: "min" }),
    ("h", Unit { dim: Dim::Time, factor: 3600.0, offset: 0.0, name: "h" }),
    ("ore", Unit { dim: Dim::Time, factor: 3600.0, offset: 0.0, name: "h" }),
    ("giorni", Unit { dim: Dim::Time, factor: 86400.0, offset: 0.0, name: "giorni" }),
    ("days", Unit { dim: Dim::Time, factor: 86400.0, offset: 0.0, name: "giorni" }),
    ("c", Unit { dim: Dim::Temp, factor: 1.0, offset: 273.15, name: "°C" }),
    ("°c", Unit { dim: Dim::Temp, factor: 1.0, offset: 273.15, name: "°C" }),
    ("f", Unit { dim: Dim::Temp, factor: 5.0 / 9.0, offset: 273.15 - 32.0 * 5.0 / 9.0, name: "°F" }),
    ("°f", Unit { dim: Dim::Temp, factor: 5.0 / 9.0, offset: 273.15 - 32.0 * 5.0 / 9.0, name: "°F" }),
    ("k", Unit { dim: Dim::Temp, factor: 1.0, offset: 0.0, name: "K" }),
];

fn unit(name: &str) -> Option<Unit> {
    let n = name.to_lowercase();
    UNITS.iter().find(|(k, _)| *k == n).map(|(_, u)| *u)
}

#[derive(Clone, Copy, Debug)]
struct Val {
    v: f64,
    unit: Option<Unit>,
    pct: bool,
}

impl Val {
    fn num(v: f64) -> Self {
        Self { v, unit: None, pct: false }
    }
    fn to_unit(self, u: Unit) -> Result<Val, String> {
        match self.unit {
            None => Ok(Val { v: self.v, unit: Some(u), pct: false }),
            Some(from) if from.dim == u.dim => {
                let base = self.v * from.factor + from.offset;
                Ok(Val { v: (base - u.offset) / u.factor, unit: Some(u), pct: false })
            }
            Some(_) => Err("unità incompatibili".into()),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
enum Tok {
    Num(f64),
    Id(String),
    Op(char),
}

fn lex(s: &str) -> Result<Vec<Tok>, String> {
    let c: Vec<char> = s.chars().collect();
    let mut out = Vec::new();
    let mut i = 0;
    while i < c.len() {
        let ch = c[i];
        if ch.is_whitespace() {
            i += 1;
        } else if ch.is_ascii_digit() || (ch == '.' && c.get(i + 1).is_some_and(|d| d.is_ascii_digit())) {
            if ch == '0' && matches!(c.get(i + 1), Some('x') | Some('X')) {
                let st = i + 2;
                let mut j = st;
                while j < c.len() && c[j].is_ascii_hexdigit() {
                    j += 1;
                }
                let h: String = c[st..j].iter().collect();
                out.push(Tok::Num(i64::from_str_radix(&h, 16).map_err(|_| "hex non valido")? as f64));
                i = j;
                continue;
            }
            let mut j = i;
            let mut txt = String::new();
            while j < c.len() {
                let d = c[j];
                if d.is_ascii_digit() || d == '.' || d == '_' {
                    if d != '_' {
                        txt.push(d);
                    }
                } else if d == ',' && c.get(j + 1).is_some_and(|x| x.is_ascii_digit()) {
                    txt.push('.');
                } else if (d == 'e' || d == 'E')
                    && (c.get(j + 1).is_some_and(|x| x.is_ascii_digit())
                        || (matches!(c.get(j + 1), Some('-') | Some('+')) && c.get(j + 2).is_some_and(|x| x.is_ascii_digit())))
                {
                    txt.push('e');
                    if matches!(c[j + 1], '-' | '+') {
                        txt.push(c[j + 1]);
                        j += 1;
                    }
                } else {
                    break;
                }
                j += 1;
            }
            out.push(Tok::Num(txt.parse().map_err(|_| format!("numero non valido: {txt}"))?));
            i = j;
        } else if ch.is_alphabetic() || ch == '_' || ch == '°' {
            let mut j = i;
            while j < c.len() && (c[j].is_alphanumeric() || c[j] == '_' || c[j] == '°') {
                j += 1;
            }
            out.push(Tok::Id(c[i..j].iter().collect()));
            i = j;
        } else {
            let op = match ch {
                '×' => '*',
                '÷' => '/',
                '→' => '>',
                '*' if c.get(i + 1) == Some(&'*') => {
                    i += 1;
                    '^'
                }
                '+' | '-' | '*' | '/' | '^' | '%' | '(' | ')' | '=' | ';' | ',' => ch,
                _ => return Err(format!("carattere non valido: {ch}")),
            };
            out.push(Tok::Op(op));
            i += 1;
        }
    }
    Ok(out)
}

struct Parser<'a> {
    t: Vec<Tok>,
    p: usize,
    vars: &'a HashMap<String, Val>,
}

impl Parser<'_> {
    fn peek(&self) -> Option<&Tok> {
        self.t.get(self.p)
    }
    fn is_op(&self, c: char) -> bool {
        self.peek() == Some(&Tok::Op(c))
    }
    fn is_id(&self, words: &[&str]) -> bool {
        matches!(self.peek(), Some(Tok::Id(s)) if words.iter().any(|w| s.eq_ignore_ascii_case(w)))
    }

    fn expr(&mut self) -> Result<Val, String> {
        let mut a = self.term()?;
        loop {
            let op = if self.is_op('+') {
                '+'
            } else if self.is_op('-') {
                '-'
            } else {
                break;
            };
            self.p += 1;
            let b = self.term()?;
            a = if b.pct && !a.pct {
                let f = if op == '+' { 1.0 + b.v } else { 1.0 - b.v };
                Val { v: a.v * f, ..a }
            } else {
                let bv = match (a.unit, b.unit) {
                    (Some(ua), Some(_)) => b.to_unit(ua)?.v,
                    _ => b.v,
                };
                let v = if op == '+' { a.v + bv } else { a.v - bv };
                Val { v, unit: a.unit.or(b.unit), pct: a.pct && b.pct }
            };
        }
        Ok(a)
    }

    fn term(&mut self) -> Result<Val, String> {
        let mut a = self.unary()?;
        loop {
            if a.pct && self.is_id(&["of", "di", "del", "della", "su"]) {
                self.p += 1;
                let b = self.unary()?;
                a = Val { v: a.v * b.v, unit: b.unit, pct: false };
                continue;
            }
            let op = if self.is_op('*') {
                '*'
            } else if self.is_op('/') {
                '/'
            } else if self.is_id(&["mod"]) {
                'm'
            } else {
                break;
            };
            self.p += 1;
            let b = self.unary()?;
            let unit = if op == '*' {
                match (a.unit, b.unit) {
                    (Some(_), Some(_)) => None,
                    (x, y) => x.or(y),
                }
            } else if b.unit.is_some() && a.unit.is_some() {
                None
            } else {
                a.unit
            };
            let v = match op {
                '*' => a.v * b.v,
                '/' => {
                    if b.v == 0.0 {
                        return Err("divisione per zero".into());
                    }
                    let bv = match (a.unit, b.unit) {
                        (Some(ua), Some(_)) => b.to_unit(ua)?.v,
                        _ => b.v,
                    };
                    a.v / bv
                }
                _ => a.v.rem_euclid(b.v),
            };
            a = Val { v, unit, pct: false };
        }
        Ok(a)
    }

    fn unary(&mut self) -> Result<Val, String> {
        if self.is_op('-') {
            self.p += 1;
            let v = self.unary()?;
            return Ok(Val { v: -v.v, ..v });
        }
        if self.is_op('+') {
            self.p += 1;
            return self.unary();
        }
        self.power()
    }

    fn power(&mut self) -> Result<Val, String> {
        let base = self.postfix()?;
        if self.is_op('^') {
            self.p += 1;
            let e = self.unary()?;
            return Ok(Val { v: base.v.powf(e.v), unit: None, pct: false });
        }
        Ok(base)
    }

    fn postfix(&mut self) -> Result<Val, String> {
        let mut v = self.primary()?;
        if self.is_op('%') {
            self.p += 1;
            v = Val { v: v.v / 100.0, unit: None, pct: true };
        }
        // Unità attaccata al numero: "16 GB"
        if v.unit.is_none()
            && !v.pct
            && let Some(Tok::Id(name)) = self.peek()
            && !self.vars.contains_key(name)
            && let Some(u) = unit(name)
        {
            self.p += 1;
            v.unit = Some(u);
        }
        Ok(v)
    }

    fn primary(&mut self) -> Result<Val, String> {
        match self.peek().cloned() {
            Some(Tok::Num(n)) => {
                self.p += 1;
                Ok(Val::num(n))
            }
            Some(Tok::Op('(')) => {
                self.p += 1;
                let v = self.expr()?;
                if !self.is_op(')') {
                    return Err("manca ')'".into());
                }
                self.p += 1;
                Ok(v)
            }
            Some(Tok::Id(name)) => {
                self.p += 1;
                let lname = name.to_lowercase();
                if self.is_op('(') {
                    self.p += 1;
                    let mut args = Vec::new();
                    if !self.is_op(')') {
                        loop {
                            args.push(self.expr()?.v);
                            if self.is_op(';') || self.is_op(',') {
                                self.p += 1;
                            } else {
                                break;
                            }
                        }
                    }
                    if !self.is_op(')') {
                        return Err("manca ')'".into());
                    }
                    self.p += 1;
                    return func(&lname, &args).map(Val::num);
                }
                if let Some(v) = self.vars.get(&name).or_else(|| self.vars.get(&lname)) {
                    return Ok(*v);
                }
                match lname.as_str() {
                    "pi" | "π" => Ok(Val::num(std::f64::consts::PI)),
                    "e" => Ok(Val::num(std::f64::consts::E)),
                    _ => Err(format!("sconosciuto: {name}")),
                }
            }
            _ => Err("espressione incompleta".into()),
        }
    }
}

fn func(name: &str, a: &[f64]) -> Result<f64, String> {
    let one = || a.first().copied().ok_or_else(|| format!("{name}: argomento mancante"));
    Ok(match name {
        "sqrt" | "radq" => one()?.sqrt(),
        "abs" => one()?.abs(),
        "round" | "arrotonda" => {
            let d = a.get(1).copied().unwrap_or(0.0);
            let m = 10f64.powf(d);
            (one()? * m).round() / m
        }
        "floor" => one()?.floor(),
        "ceil" => one()?.ceil(),
        "ln" => one()?.ln(),
        "log" => one()?.log10(),
        "log2" => one()?.log2(),
        "exp" => one()?.exp(),
        "sin" => one()?.to_radians().sin(),
        "cos" => one()?.to_radians().cos(),
        "tan" => one()?.to_radians().tan(),
        "min" if !a.is_empty() => a.iter().copied().fold(f64::INFINITY, f64::min),
        "max" if !a.is_empty() => a.iter().copied().fold(f64::NEG_INFINITY, f64::max),
        "sum" | "somma" => a.iter().sum(),
        "avg" | "media" if !a.is_empty() => a.iter().sum::<f64>() / a.len() as f64,
        _ => return Err(format!("funzione sconosciuta: {name}")),
    })
}

pub fn fmt_num(v: f64) -> String {
    if !v.is_finite() {
        return "non definito".into();
    }
    let a = v.abs();
    if a != 0.0 && !(1e-6..1e15).contains(&a) {
        return format!("{v:e}");
    }
    let s = format!("{:.10}", v);
    let s = s.trim_end_matches('0').trim_end_matches('.');
    if s == "-0" { "0".into() } else { s.into() }
}

fn fmt_val(v: &Val) -> String {
    let n = if v.pct { format!("{}%", fmt_num(v.v * 100.0)) } else { fmt_num(v.v) };
    match v.unit {
        Some(u) => format!("{n} {}", u.name),
        None => n,
    }
}

pub struct LineResult {
    pub expr: String,
    pub result: String,
    pub error: bool,
}

/// Valuta un intero documento: una espressione per riga, le variabili persistono tra le righe.
pub fn eval_document(text: &str) -> Vec<LineResult> {
    let mut vars: HashMap<String, Val> = HashMap::new();
    let mut out = Vec::new();
    for raw in text.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') || line.starts_with("//") || line.starts_with('>') {
            continue;
        }
        let res = eval_line(line, &mut vars);
        match res {
            Some(Ok(v)) => {
                vars.insert("ans".into(), v);
                out.push(LineResult { expr: line.into(), result: format!("= {}", fmt_val(&v)), error: false });
            }
            Some(Err(e)) => out.push(LineResult { expr: line.into(), result: e, error: true }),
            None => {}
        }
    }
    out
}

fn eval_line(line: &str, vars: &mut HashMap<String, Val>) -> Option<Result<Val, String>> {
    // Etichetta facoltativa: "Totale: 1250 * 1.22"
    let body = match line.split_once(':') {
        Some((label, rest)) if !label.chars().any(|c| c.is_ascii_digit()) && !rest.trim().is_empty() => rest.trim(),
        _ => line,
    };
    let toks = match lex(body) {
        Ok(t) => t,
        Err(e) => return if body.chars().any(|c| c.is_ascii_digit()) { Some(Err(e)) } else { None },
    };
    if toks.is_empty() {
        return None;
    }
    // Assegnazione "nome = espressione"
    let (assign, start) = match (&toks.first(), toks.get(1)) {
        (Some(Tok::Id(n)), Some(Tok::Op('='))) => (Some(n.clone()), 2),
        _ => (None, 0),
    };
    let has_value = toks.iter().any(|t| matches!(t, Tok::Num(_)))
        || toks.iter().any(|t| matches!(t, Tok::Id(n) if vars.contains_key(n) || n == "pi"));
    if !has_value {
        return None;
    }
    let mut p = Parser { t: toks[start..].to_vec(), p: 0, vars };
    let r = (|| {
        let mut v = p.expr()?;
        if p.is_id(&["in", "to", "a"]) || p.is_op('>') {
            p.p += 1;
            match p.peek().cloned() {
                Some(Tok::Id(u)) => {
                    let u = unit(&u).ok_or_else(|| format!("unità sconosciuta: {u}"))?;
                    p.p += 1;
                    v = v.to_unit(u)?;
                }
                _ => return Err("unità di destinazione mancante".to_string()),
            }
        }
        if p.p < p.t.len() {
            return Err("testo in eccesso".to_string());
        }
        Ok(v)
    })();
    if let (Some(name), Ok(v)) = (assign, &r) {
        vars.insert(name, *v);
    }
    // Righe di prosa con numeri sparsi non vanno segnalate come errore rumoroso
    if r.is_err() && line.split_whitespace().count() > 6 {
        return None;
    }
    Some(r)
}

#[cfg(test)]
mod tests {
    use super::*;
    fn one(s: &str) -> String {
        eval_document(s).pop().map(|r| r.result).unwrap_or_default()
    }
    #[test]
    fn basics() {
        assert_eq!(one("1250 * 1.22"), "= 1525");
        assert_eq!(one("16 GB in MB"), "= 16384 MB");
        assert_eq!(one("2^10"), "= 1024");
        assert_eq!(one("100 + 22%"), "= 122");
        assert_eq!(one("20% di 50"), "= 10");
        assert_eq!(one("iva = 22%\n1000 + iva"), "= 1220");
        assert_eq!(one("1,5 * 2"), "= 3");
        assert_eq!(one("100 C in F"), "= 212 °F");
        assert_eq!(one("max(3; 7; 2)"), "= 7");
        assert_eq!(one("Totale: 10 + 5"), "= 15");
        assert!(eval_document("solo testo qui").is_empty());
    }
}
