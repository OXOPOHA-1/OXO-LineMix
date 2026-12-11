//! The little language JS effects are written in.
//!
//! A JS effect is a text file: a few lines describing its sliders, then
//! pieces of code that run when the effect starts, when a slider moves, once
//! per block and once per sample. The code is arithmetic on named numbers,
//! with one large array of numbers for delay lines and tables.
//!
//! This module turns such code into a tree once, away from the audio
//! thread, and then walks the tree for every sample. Walking allocates
//! nothing, except that the array grows a page at a time the first time a
//! page is written to.

use std::collections::HashMap;
use std::sync::{Arc, LazyLock};
use std::time::Instant;

/// Two numbers this close count as equal, and a number this close to zero
/// counts as false.
const CLOSE: f64 = 0.00001;
/// The array has this many pages of this many numbers at most.
const PAGE: usize = 1 << 16;
const PAGES: usize = 128;
/// No loop runs longer than this.
const LOOP_LIMIT: u32 = 1 << 20;

/// The transform works on this many pairs at most.
const LARGEST_TRANSFORM: usize = 32768;
/// A function takes this many values at most.
const MAX_ARGUMENTS: usize = 16;
/// Brackets, prefix signs and the like nest this deep at most in the code:
/// the parser calls itself once for each, and must not run out of stack on
/// text somebody made up.
const MAX_NESTING: u32 = 128;
/// No expression is taller than this (a long sum is as tall as it is long,
/// though it needs no brackets), since evaluating it calls itself as deep.
const MAX_HEIGHT: u32 = 256;
/// Script-defined functions call each other this deep at most.
const MAX_CALL_DEPTH: u32 = 64;
/// The sizes the modified cosine transform comes in.
const MDCT_SIZES: std::ops::RangeInclusive<usize> = 64..=4096;
/// Data files one running effect can have open at once.
const OPEN_FILES: usize = 16;
/// The evaluator calls itself this deep at most, over all active calls
/// together: the call depth alone says little when each body is tall.
const MAX_FRAMES: u32 = 2048;

const NONE: u32 = u32::MAX;

#[derive(Clone, Copy, Debug, PartialEq)]
enum Bin {
    Add,
    Sub,
    Mul,
    Div,
    Mod,
    Pow,
    Shl,
    Shr,
    Or,
    And,
    Xor,
    Eq,
    Exact,
    Ne,
    NotExact,
    Lt,
    Gt,
    Le,
    Ge,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Fn1 {
    Sin,
    Cos,
    Tan,
    Asin,
    Acos,
    Atan,
    Sqr,
    Sqrt,
    Exp,
    Log,
    Log10,
    Abs,
    Sign,
    Rand,
    Floor,
    Ceil,
    InvSqrt,
    /// Evaluates its argument and gives zero: for calls that only matter
    /// to a host with a timeline or a screen.
    Nothing,
    /// Evaluates its argument and gives -1: "no change of this slider is
    /// coming in this block", which is always so without a timeline.
    NoChange,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Fn2 {
    Atan2,
    Pow,
    Min,
    Max,
}

#[derive(Clone, Copy, Debug)]
enum Node {
    Num(f64),
    Var(u32),
    /// The array at `base + index` (`index` may be absent).
    Mem(u32, u32),
    /// A variable chosen by number at run time: `spl(n)` or `slider(n)`.
    Indexed(u32, u32),
    /// Several expressions in a row; the value is the last one's.
    Seq(u32, u32),
    Neg(u32),
    Not(u32),
    Bin(Bin, u32, u32),
    AndAlso(u32, u32),
    OrElse(u32, u32),
    If(u32, u32, u32),
    Assign(u32, u32),
    OpAssign(Bin, u32, u32),
    Loop(u32, u32),
    /// Repeat the body while its own value is true.
    Repeat(u32),
    While(u32, u32),
    Call1(Fn1, u32),
    Call2(Fn2, u32, u32),
    Memset(u32, u32, u32),
    Memcpy(u32, u32, u32),
    /// A function of the script's own: its number and its arguments.
    User(u32, u32, u32),
    /// The transform of pairs (real, imaginary) in the array, there or back.
    Fft(bool, u32, u32),
    /// Multiply the pairs at the first place by the pairs at the second.
    Convolve(u32, u32, u32),
    /// The modified cosine transform of the numbers in the array, there or
    /// back: the place and the size.
    Mdct(bool, u32, u32),
    /// Open a data file: the folder of the slider it is chosen with
    /// (`NONE` for none) and the slider's value.
    FileOpen(u32, u32),
    /// Another call on an open data file, with its values in the lists.
    File(FileOp, u32, u32),
    /// Seconds on a clock that runs from when this program started.
    Clock,
}

/// What can be done with an open data file.
#[derive(Clone, Copy, Debug, PartialEq)]
enum FileOp {
    Close,
    Avail,
    Text,
    Var,
    Mem,
    Riff,
}

/// A data file an effect may read: read and taken apart beforehand, away
/// from the audio thread, in each of the ways the effect may ask for it.
pub(crate) struct DataFile {
    /// The bytes as 32-bit numbers, for plain reading.
    raw: Vec<f64>,
    /// The numbers written in it, if it is text.
    text: Option<Vec<f64>>,
    /// The samples, one channel after the other in each frame, the number
    /// of channels and the sample rate, if it is a WAV file.
    riff: Option<(Vec<f64>, u32, u32)>,
}

impl DataFile {
    pub(crate) fn parse(bytes: &[u8]) -> Self {
        let raw = bytes.chunks_exact(4).map(|b| f32::from_le_bytes([b[0], b[1], b[2], b[3]]) as f64).collect();
        let text = std::str::from_utf8(bytes).ok().filter(|text| !text.contains('\0')).map(|text| {
            text.lines()
                .map(|line| line.split("//").next().unwrap_or(""))
                .flat_map(|line| line.split(|c: char| c.is_whitespace() || c == ',' || c == ';'))
                .filter_map(|word| word.parse::<f64>().ok())
                .filter(|number| number.is_finite())
                .collect()
        });
        let riff = super::convolve::read_wav(bytes).ok().map(|wave| {
            let channels = wave.channels.len();
            let frames = wave.channels.iter().map(Vec::len).min().unwrap_or(0);
            let samples = (0..frames).flat_map(|frame| wave.channels.iter().map(move |channel| channel[frame] as f64)).collect();
            (samples, channels as u32, wave.rate)
        });
        Self { raw, text, riff }
    }
}

/// How an open data file is being read.
#[derive(Clone, Copy, PartialEq)]
enum Mode {
    Raw,
    Text,
    Riff,
}

/// A data file opened by a running effect, and how far it has been read.
struct Open {
    file: Arc<DataFile>,
    mode: Mode,
    at: usize,
}

impl Open {
    fn values(&self) -> &[f64] {
        match self.mode {
            Mode::Raw => &self.file.raw,
            Mode::Text => self.file.text.as_deref().unwrap_or(&[]),
            Mode::Riff => self.file.riff.as_ref().map_or(&[], |(samples, ..)| samples),
        }
    }

    fn left(&self) -> usize {
        self.values().len().saturating_sub(self.at)
    }
}

struct Function {
    params: Vec<u32>,
    body: u32,
    /// How many evaluator calls deep a run of the body goes, with some to spare.
    height: u32,
}

/// Code ready to run. Shared by every running copy of the effect.
pub(crate) struct Program {
    nodes: Vec<Node>,
    /// For each node, how many levels of nodes there are below it and itself.
    heights: Vec<u32>,
    /// Some code compiled so far is taller than [`MAX_HEIGHT`].
    too_tall: bool,
    lists: Vec<u32>,
    functions: Vec<Function>,
    names: HashMap<String, u32>,
    /// How many variables there are (function names share the map above).
    slots: u32,
    /// The code uses the transform, which needs room to work in.
    transforms: bool,
    /// Variables `spl0..` and `slider1..`, for [`Node::Indexed`].
    spl: [u32; 64],
    slider: [u32; 65],
    /// The files a slider chooses among: the slider's variable, and the
    /// files of its folder in the order of its positions.
    folders: Vec<(u32, Vec<Arc<DataFile>>)>,
}

impl Program {
    pub(crate) fn new() -> Self {
        let mut program = Self {
            nodes: Vec::new(),
            heights: Vec::new(),
            too_tall: false,
            lists: Vec::new(),
            functions: Vec::new(),
            names: HashMap::new(),
            slots: 0,
            transforms: false,
            spl: [0; 64],
            slider: [0; 65],
            folders: Vec::new(),
        };
        for index in 0..64 {
            program.spl[index] = program.variable(&format!("spl{index}"));
        }
        for index in 1..65 {
            program.slider[index] = program.variable(&format!("slider{index}"));
        }
        program.slider[0] = program.slider[1];
        program
    }

    /// The slot of a variable, made on first mention. Names ignore case.
    pub(crate) fn variable(&mut self, name: &str) -> u32 {
        let name = name.to_ascii_lowercase();
        if let Some(slot) = self.names.get(&name) {
            return *slot;
        }
        let slot = self.slots;
        self.slots += 1;
        self.names.insert(name, slot);
        slot
    }

    pub(crate) fn variables(&self) -> usize {
        self.slots as usize
    }

    /// The slot of a variable that exists, for looking at it from outside.
    #[cfg(test)]
    pub(crate) fn slot_of(&self, name: &str) -> Option<u32> {
        self.names.get(&name.to_ascii_lowercase()).copied()
    }

    /// The variable `slot` is a slider that chooses among `files`: what
    /// `file_open` of it opens. Give these before compiling.
    pub(crate) fn data_folder(&mut self, slot: u32, files: Vec<Arc<DataFile>>) {
        self.folders.push((slot, files));
    }

    /// Compile a piece of code; gives the root to hand to [`State::run`].
    pub(crate) fn compile(&mut self, code: &str) -> Result<u32, String> {
        let tokens = tokenise(code)?;
        self.too_tall = false;
        let mut parser = Parser { program: self, tokens, at: 0, scope: None, nesting: 0 };
        let root = parser.block()?;
        if parser.at < parser.tokens.len() {
            return Err(format!("unexpected {}", parser.describe()));
        }
        if self.too_tall {
            return Err("expressions nested too deeply".into());
        }
        Ok(root)
    }

    fn push(&mut self, node: Node) -> u32 {
        let height = 1 + self.reach(&node);
        self.too_tall |= height > MAX_HEIGHT;
        self.nodes.push(node);
        self.heights.push(height);
        self.nodes.len() as u32 - 1
    }

    /// A node, or the number it comes to when everything it works on is
    /// already a number. What rolls a die is left alone.
    fn make(&mut self, node: Node) -> u32 {
        let number = |program: &Self, at: u32| match program.nodes[at as usize] {
            Node::Num(value) => Some(value),
            _ => None,
        };
        let folded = match node {
            Node::Neg(a) => number(self, a).map(|a| -a),
            Node::Not(a) => number(self, a).map(|a| truth(a.abs() < CLOSE)),
            Node::Bin(op, a, b) => number(self, a).zip(number(self, b)).map(|(a, b)| binary(op, a, b)),
            Node::AndAlso(a, b) => number(self, a).zip(number(self, b)).map(|(a, b)| truth(a.abs() >= CLOSE && b.abs() >= CLOSE)),
            Node::OrElse(a, b) => number(self, a).zip(number(self, b)).map(|(a, b)| truth(a.abs() >= CLOSE || b.abs() >= CLOSE)),
            Node::Call1(function, a) if !matches!(function, Fn1::Rand | Fn1::Nothing | Fn1::NoChange) => number(self, a).map(|a| math(function, a)),
            Node::Call2(function, a, b) => number(self, a).zip(number(self, b)).map(|(a, b)| math2(function, a, b)),
            _ => None,
        };
        self.push(folded.map_or(node, Node::Num))
    }

    fn height_of(&self, node: u32) -> u32 {
        if node == NONE { 0 } else { self.heights[node as usize] }
    }

    /// The height of what a node works on.
    fn reach(&self, node: &Node) -> u32 {
        let list = |start: u32, count: u32| (start..start + count).map(|item| self.height_of(self.lists[item as usize])).max().unwrap_or(0);
        let tallest = |parts: &[u32]| parts.iter().map(|part| self.height_of(*part)).max().unwrap_or(0);
        match *node {
            Node::Num(_) | Node::Var(_) | Node::Clock => 0,
            Node::Mdct(_, a, b) | Node::FileOpen(a, b) => tallest(&[a, b]),
            Node::File(_, start, count) => list(start, count),
            Node::Mem(a, b) | Node::Bin(_, a, b) | Node::AndAlso(a, b) | Node::OrElse(a, b) => tallest(&[a, b]),
            Node::Assign(a, b) | Node::OpAssign(_, a, b) | Node::Loop(a, b) | Node::While(a, b) | Node::Fft(_, a, b) => tallest(&[a, b]),
            Node::Call2(_, a, b) => tallest(&[a, b]),
            Node::Indexed(_, a) | Node::Neg(a) | Node::Not(a) | Node::Repeat(a) | Node::Call1(_, a) => tallest(&[a]),
            Node::If(a, b, c) | Node::Memset(a, b, c) | Node::Memcpy(a, b, c) | Node::Convolve(a, b, c) => tallest(&[a, b, c]),
            Node::Seq(start, count) | Node::User(_, start, count) => list(start, count),
        }
    }
}

// ----------------------------------------------------------- tokens ----

#[derive(Clone, Debug, PartialEq)]
enum Token {
    Num(f64),
    Name(String),
    /// An operator or a piece of punctuation.
    Sign(&'static str),
}

/// Longest first, so that "==" is not read as two "=".
const SIGNS: [&str; 40] = [
    "===", "!==", "==", "!=", "<=", ">=", "&&", "||", "<<", ">>", "+=", "-=", "*=", "/=", "%=", "^=", "|=", "&=", "~=", "+", "-", "*",
    "/", "%", "^", "|", "&", "~", "!", "<", ">", "=", "?", ":", ";", ",", "(", ")", "[", "]",
];

fn tokenise(code: &str) -> Result<Vec<Token>, String> {
    let text: Vec<char> = code.chars().collect();
    let mut tokens = Vec::new();
    let mut at = 0;
    while at < text.len() {
        let c = text[at];
        if c.is_whitespace() {
            at += 1;
        } else if c == '/' && text.get(at + 1) == Some(&'/') {
            while at < text.len() && text[at] != '\n' {
                at += 1;
            }
        } else if c == '/' && text.get(at + 1) == Some(&'*') {
            at += 2;
            while at < text.len() && !(text[at] == '*' && text.get(at + 1) == Some(&'/')) {
                at += 1;
            }
            at = (at + 2).min(text.len());
        } else if c == '$' {
            // $pi, $e, $phi, $x7F, $'a', $~8
            at += 1;
            if text.get(at) == Some(&'\'') {
                // Without the closing quote the next two characters would be swallowed whole.
                let value = *text.get(at + 1).ok_or("a cut-off character constant")? as u32;
                if text.get(at + 2) != Some(&'\'') {
                    return Err("a character constant without its closing quote".into());
                }
                tokens.push(Token::Num(value as f64));
                at += 3;
            } else if text.get(at) == Some(&'~') {
                let start = at + 1;
                at = start;
                while at < text.len() && text[at].is_ascii_digit() {
                    at += 1;
                }
                let bits: u32 = text[start..at].iter().collect::<String>().parse().map_err(|_| "a bad $~ constant")?;
                tokens.push(Token::Num(((1u64 << bits.min(53)) - 1) as f64));
            } else {
                let start = at;
                while at < text.len() && text[at].is_ascii_alphanumeric() {
                    at += 1;
                }
                let word: String = text[start..at].iter().collect::<String>().to_ascii_lowercase();
                let value = match word.as_str() {
                    "pi" => std::f64::consts::PI,
                    "e" => std::f64::consts::E,
                    "phi" => std::f64::consts::GOLDEN_RATIO,
                    hex if hex.starts_with('x') => {
                        i64::from_str_radix(&hex[1..], 16).map_err(|_| format!("a bad number ${word}"))? as f64
                    }
                    _ => return Err(format!("an unknown constant ${word}")),
                };
                tokens.push(Token::Num(value));
            }
        } else if c.is_ascii_digit() || (c == '.' && text.get(at + 1).is_some_and(char::is_ascii_digit)) {
            let start = at;
            if c == '0' && matches!(text.get(at + 1), Some('x' | 'X')) {
                at += 2;
                while at < text.len() && text[at].is_ascii_hexdigit() {
                    at += 1;
                }
                let digits: String = text[start + 2..at].iter().collect();
                tokens.push(Token::Num(i64::from_str_radix(&digits, 16).map_err(|_| "a bad hexadecimal number")? as f64));
                continue;
            }
            while at < text.len() && (text[at].is_ascii_digit() || text[at] == '.') {
                at += 1;
            }
            // An exponent, if what follows really is one.
            if matches!(text.get(at), Some('e' | 'E')) {
                let mut end = at + 1;
                if matches!(text.get(end), Some('+' | '-')) {
                    end += 1;
                }
                if text.get(end).is_some_and(char::is_ascii_digit) {
                    while end < text.len() && text[end].is_ascii_digit() {
                        end += 1;
                    }
                    at = end;
                }
            }
            let digits: String = text[start..at].iter().collect();
            tokens.push(Token::Num(digits.parse().map_err(|_| format!("a bad number {digits}"))?));
        } else if c.is_alphabetic() || c == '_' {
            let start = at;
            while at < text.len() && (text[at].is_alphanumeric() || text[at] == '_' || text[at] == '.') {
                at += 1;
            }
            tokens.push(Token::Name(text[start..at].iter().collect::<String>().to_ascii_lowercase()));
        } else if c == '"' || c == '#' {
            return Err("text strings, which this cannot run".into());
        } else {
            let rest: String = text[at..(at + 3).min(text.len())].iter().collect();
            let sign = SIGNS.iter().find(|sign| rest.starts_with(**sign)).ok_or_else(|| format!("a stray {c:?}"))?;
            tokens.push(Token::Sign(sign));
            at += sign.len();
        }
    }
    Ok(tokens)
}

// ----------------------------------------------------------- parser ----

struct Parser<'a> {
    program: &'a mut Program,
    tokens: Vec<Token>,
    at: usize,
    /// Inside a function: its name, and the names that are its own.
    scope: Option<(String, Vec<String>)>,
    /// How many expressions are open at the moment, to be held to [`MAX_NESTING`].
    nesting: u32,
}

impl Parser<'_> {
    /// Note one more open level, or refuse it.
    fn open(&mut self) -> Result<(), String> {
        if self.nesting >= MAX_NESTING {
            return Err("expressions nested too deeply".into());
        }
        self.nesting += 1;
        Ok(())
    }

    fn describe(&self) -> String {
        match self.tokens.get(self.at) {
            Some(Token::Num(value)) => format!("number {value}"),
            Some(Token::Name(name)) => format!("name {name}"),
            Some(Token::Sign(sign)) => format!("\"{sign}\""),
            None => "end of code".into(),
        }
    }

    fn is(&self, sign: &str) -> bool {
        matches!(self.tokens.get(self.at), Some(Token::Sign(found)) if *found == sign)
    }

    fn eat(&mut self, sign: &str) -> bool {
        let found = self.is(sign);
        if found {
            self.at += 1;
        }
        found
    }

    fn expect(&mut self, sign: &str) -> Result<(), String> {
        if self.eat(sign) { Ok(()) } else { Err(format!("\"{sign}\" expected, found {}", self.describe())) }
    }

    /// Whether what comes next ends a run of expressions.
    fn at_end(&self) -> bool {
        self.at >= self.tokens.len() || self.is(")") || self.is("]") || self.is(",")
    }

    fn var(&mut self, name: &str) -> u32 {
        match &self.scope {
            Some((function, own)) if own.iter().any(|known| known == name) => {
                self.program.variable(&format!("{function}::{name}"))
            }
            _ => self.program.variable(name),
        }
    }

    /// Expressions separated by semicolons, up to a closing bracket or comma.
    fn block(&mut self) -> Result<u32, String> {
        let mut items = Vec::new();
        loop {
            while self.eat(";") {}
            if self.at_end() {
                break;
            }
            if matches!(self.tokens.get(self.at), Some(Token::Name(name)) if name == "function") {
                self.function()?;
                continue;
            }
            items.push(self.assignment()?);
            if !self.is(";") && !self.at_end() {
                return Err(format!("\";\" expected, found {}", self.describe()));
            }
        }
        Ok(match items.len() {
            0 => self.program.push(Node::Num(0.0)),
            1 => items[0],
            count => {
                let start = self.program.lists.len() as u32;
                self.program.lists.extend(items);
                self.program.push(Node::Seq(start, count as u32))
            }
        })
    }

    /// `function name(a, b) local(c d) ( body )`.
    fn function(&mut self) -> Result<(), String> {
        self.at += 1;
        let Some(Token::Name(name)) = self.tokens.get(self.at).cloned() else {
            return Err("a function without a name".into());
        };
        self.at += 1;
        let mut own = self.names_in_brackets()?;
        let params = own.clone();
        while let Some(Token::Name(word)) = self.tokens.get(self.at).cloned() {
            match word.as_str() {
                "local" | "static" => {
                    self.at += 1;
                    own.extend(self.names_in_brackets()?);
                }
                "global" | "globals" => {
                    self.at += 1;
                    self.names_in_brackets()?;
                }
                "instance" => return Err("functions with instance variables, which this cannot run".into()),
                _ => break,
            }
        }
        if self.scope.is_some() {
            return Err("a function inside a function".into());
        }
        if params.len() > MAX_ARGUMENTS {
            return Err(format!("{name}() with more than {MAX_ARGUMENTS} values"));
        }
        // Known by number before its body is read, so that later code can call it.
        let number = self.program.functions.len() as u32;
        let slots = params.iter().map(|param| self.program.variable(&format!("{name}::{param}"))).collect();
        self.program.functions.push(Function { params: slots, body: NONE, height: 0 });
        self.program.names.insert(format!("{name}()"), number);
        self.scope = Some((name, own));
        self.expect("(")?;
        let body = self.block()?;
        self.expect(")")?;
        self.scope = None;
        let function = &mut self.program.functions[number as usize];
        function.body = body;
        function.height = self.program.heights[body as usize] + 2;
        Ok(())
    }

    fn names_in_brackets(&mut self) -> Result<Vec<String>, String> {
        self.expect("(")?;
        let mut names = Vec::new();
        while !self.eat(")") {
            match self.tokens.get(self.at).cloned() {
                Some(Token::Name(name)) => names.push(name),
                Some(Token::Sign(",")) => {}
                _ => return Err(format!("a name expected, found {}", self.describe())),
            }
            self.at += 1;
        }
        Ok(names)
    }

    /// A whole expression.
    fn assignment(&mut self) -> Result<u32, String> {
        self.open()?;
        let result = self.ternary();
        self.nesting -= 1;
        result
    }

    /// `target = value`, if that is what follows `target`. An assignment
    /// takes only the value right before it as its target and everything
    /// after it as its value: `a && b = 0` sets `b`, and only when `a`.
    fn assigned(&mut self, target: u32) -> Result<u32, String> {
        let op = match self.tokens.get(self.at) {
            Some(Token::Sign(sign)) => match *sign {
                "=" => None,
                "+=" => Some(Bin::Add),
                "-=" => Some(Bin::Sub),
                "*=" => Some(Bin::Mul),
                "/=" => Some(Bin::Div),
                "%=" => Some(Bin::Mod),
                "^=" => Some(Bin::Pow),
                "|=" => Some(Bin::Or),
                "&=" => Some(Bin::And),
                "~=" => Some(Bin::Xor),
                _ => return Ok(target),
            },
            _ => return Ok(target),
        };
        if !matches!(self.program.nodes[target as usize], Node::Var(_) | Node::Mem(..) | Node::Indexed(..)) {
            return Err("an assignment to something that cannot hold a value".into());
        }
        self.at += 1;
        let value = self.assignment()?;
        Ok(self.program.push(match op {
            None => Node::Assign(target, value),
            Some(op) => Node::OpAssign(op, target, value),
        }))
    }

    fn ternary(&mut self) -> Result<u32, String> {
        let condition = self.binary(0)?;
        if !self.eat("?") {
            return Ok(condition);
        }
        let then = self.assignment()?;
        let otherwise = if self.eat(":") { self.assignment()? } else { NONE };
        Ok(self.program.push(Node::If(condition, then, otherwise)))
    }

    /// Binary operators, loosest first. Each level is left to right.
    fn binary(&mut self, level: usize) -> Result<u32, String> {
        const LEVELS: [&[&str]; 8] = [
            &["||", "&&"],
            &["===", "!==", "==", "!=", "<=", ">=", "<", ">"],
            &["|", "&", "~"],
            &["+", "-"],
            &["*", "/"],
            &["<<", ">>"],
            &["%"],
            &["^"],
        ];
        if level == LEVELS.len() {
            return self.unary();
        }
        let mut left = self.binary(level + 1)?;
        loop {
            let Some(Token::Sign(sign)) = self.tokens.get(self.at) else { return Ok(left) };
            let sign = *sign;
            if !LEVELS[level].contains(&sign) {
                return Ok(left);
            }
            self.at += 1;
            let right = self.binary(level + 1)?;
            left = self.program.make(match sign {
                "||" => Node::OrElse(left, right),
                "&&" => Node::AndAlso(left, right),
                _ => Node::Bin(
                    match sign {
                        "===" => Bin::Exact,
                        "!==" => Bin::NotExact,
                        "==" => Bin::Eq,
                        "!=" => Bin::Ne,
                        "<=" => Bin::Le,
                        ">=" => Bin::Ge,
                        "<" => Bin::Lt,
                        ">" => Bin::Gt,
                        "|" => Bin::Or,
                        "&" => Bin::And,
                        "~" => Bin::Xor,
                        "+" => Bin::Add,
                        "-" => Bin::Sub,
                        "*" => Bin::Mul,
                        "/" => Bin::Div,
                        "<<" => Bin::Shl,
                        ">>" => Bin::Shr,
                        "%" => Bin::Mod,
                        _ => Bin::Pow,
                    },
                    left,
                    right,
                ),
            });
        }
    }

    fn unary(&mut self) -> Result<u32, String> {
        let prefix = if self.eat("!") {
            Node::Not
        } else if self.eat("-") {
            Node::Neg
        } else if self.eat("+") {
            // Nothing to build, but still one more level to come back out of.
            self.open()?;
            let value = self.unary();
            self.nesting -= 1;
            return value;
        } else {
            return self.postfix();
        };
        self.open()?;
        let value = self.unary();
        self.nesting -= 1;
        Ok(self.program.make(prefix(value?)))
    }

    /// A value, with any number of `[index]` after it, and an assignment if
    /// one follows.
    fn postfix(&mut self) -> Result<u32, String> {
        let mut value = self.primary()?;
        while self.eat("[") {
            let index = if self.is("]") { NONE } else { self.block()? };
            self.expect("]")?;
            value = self.program.push(Node::Mem(value, index));
        }
        self.assigned(value)
    }

    fn arguments(&mut self) -> Result<Vec<u32>, String> {
        self.expect("(")?;
        let mut arguments = Vec::new();
        if self.eat(")") {
            return Ok(arguments);
        }
        loop {
            arguments.push(self.block()?);
            if self.eat(")") {
                return Ok(arguments);
            }
            self.expect(",")?;
        }
    }

    fn primary(&mut self) -> Result<u32, String> {
        match self.tokens.get(self.at).cloned() {
            Some(Token::Num(value)) => {
                self.at += 1;
                Ok(self.program.push(Node::Num(value)))
            }
            Some(Token::Sign("(")) => {
                self.at += 1;
                let inner = self.block()?;
                self.expect(")")?;
                Ok(inner)
            }
            Some(Token::Name(name)) => {
                self.at += 1;
                if !self.is("(") {
                    let slot = self.var(&name);
                    return Ok(self.program.push(Node::Var(slot)));
                }
                self.call(&name)
            }
            _ => Err(format!("a value expected, found {}", self.describe())),
        }
    }

    fn call(&mut self, name: &str) -> Result<u32, String> {
        let arguments = self.arguments()?;
        let count = |wanted: usize| {
            if arguments.len() == wanted {
                Ok(())
            } else {
                Err(format!("{name}() takes {wanted} values, not {}", arguments.len()))
            }
        };
        if name == "while" {
            count(1)?;
            // `while (condition) ( body )`, or the older `while ( body; condition )`.
            if self.eat("(") {
                let body = self.block()?;
                self.expect(")")?;
                return Ok(self.program.push(Node::While(arguments[0], body)));
            }
            return Ok(self.program.push(Node::Repeat(arguments[0])));
        }
        if let Some(number) = self.program.names.get(&format!("{name}()")).copied() {
            count(self.program.functions[number as usize].params.len())?;
            let start = self.program.lists.len() as u32;
            let length = arguments.len() as u32;
            self.program.lists.extend(arguments);
            return Ok(self.program.push(Node::User(number, start, length)));
        }
        let one = |function| -> Result<Node, String> {
            count(1)?;
            Ok(Node::Call1(function, arguments[0]))
        };
        let two = |function| -> Result<Node, String> {
            count(2)?;
            Ok(Node::Call2(function, arguments[0], arguments[1]))
        };
        let node = match name {
            "sin" => one(Fn1::Sin)?,
            "cos" => one(Fn1::Cos)?,
            "tan" => one(Fn1::Tan)?,
            "asin" => one(Fn1::Asin)?,
            "acos" => one(Fn1::Acos)?,
            "atan" => one(Fn1::Atan)?,
            "sqr" => one(Fn1::Sqr)?,
            "sqrt" => one(Fn1::Sqrt)?,
            "exp" => one(Fn1::Exp)?,
            "log" => one(Fn1::Log)?,
            "log10" => one(Fn1::Log10)?,
            "abs" => one(Fn1::Abs)?,
            "sign" => one(Fn1::Sign)?,
            "rand" => one(Fn1::Rand)?,
            "floor" => one(Fn1::Floor)?,
            "ceil" => one(Fn1::Ceil)?,
            "invsqrt" => one(Fn1::InvSqrt)?,
            "atan2" => two(Fn2::Atan2)?,
            "pow" => two(Fn2::Pow)?,
            "min" => two(Fn2::Min)?,
            "max" => two(Fn2::Max)?,
            "loop" => {
                count(2)?;
                Node::Loop(arguments[0], arguments[1])
            }
            "memset" => {
                count(3)?;
                Node::Memset(arguments[0], arguments[1], arguments[2])
            }
            "memcpy" => {
                count(3)?;
                Node::Memcpy(arguments[0], arguments[1], arguments[2])
            }
            "fft" | "ifft" => {
                count(2)?;
                self.program.transforms = true;
                Node::Fft(name == "ifft", arguments[0], arguments[1])
            }
            // The transform here leaves its result in plain order, so
            // putting it in order and back is nothing to do.
            "fft_permute" | "fft_ipermute" => {
                count(2)?;
                Node::Call1(Fn1::Nothing, arguments[0])
            }
            "convolve_c" => {
                count(3)?;
                Node::Convolve(arguments[0], arguments[1], arguments[2])
            }
            "mdct" | "imdct" => {
                count(2)?;
                self.program.transforms = true;
                Node::Mdct(name == "imdct", arguments[0], arguments[1])
            }
            "file_open" => {
                count(1)?;
                // Opened through a slider that chooses a file, as data files
                // are: the slider's own variable says which folder.
                let folder = match self.program.nodes[arguments[0] as usize] {
                    Node::Var(slot) => self.program.folders.iter().position(|(own, _)| *own == slot).map_or(NONE, |index| index as u32),
                    _ => NONE,
                };
                Node::FileOpen(folder, arguments[0])
            }
            "file_close" | "file_avail" | "file_text" | "file_var" | "file_mem" | "file_riff" => {
                let (op, wanted) = match name {
                    "file_close" => (FileOp::Close, 1),
                    "file_avail" => (FileOp::Avail, 1),
                    "file_text" => (FileOp::Text, 1),
                    "file_var" => (FileOp::Var, 2),
                    "file_mem" => (FileOp::Mem, 3),
                    _ => (FileOp::Riff, 3),
                };
                count(wanted)?;
                let start = self.program.lists.len() as u32;
                self.program.lists.extend(&arguments);
                Node::File(op, start, wanted as u32)
            }
            "time_precise" => {
                count(0)?;
                Node::Clock
            }
            "slider_next_chg" => {
                count(2)?;
                Node::Call1(Fn1::NoChange, arguments[0])
            }
            "spl" => {
                count(1)?;
                Node::Indexed(0, arguments[0])
            }
            "slider" => {
                count(1)?;
                Node::Indexed(1, arguments[0])
            }
            // These tell a host about things this one does not have: a
            // timeline to write automation to, memory to hand back.
            "sliderchange" | "slider_automate" | "freembuf" | "slider_show" | "export_buffer_to_project" => {
                let argument = match arguments.first() {
                    Some(argument) => *argument,
                    None => self.program.push(Node::Num(0.0)),
                };
                Node::Call1(Fn1::Nothing, argument)
            }
            _ => return Err(format!("{name}(), which this cannot run")),
        };
        Ok(self.program.make(node))
    }
}

// ------------------------------------------------------------ running ----

/// The numbers of one running copy of an effect.
pub(crate) struct State {
    pub(crate) vars: Vec<f64>,
    pages: Vec<Option<Box<[f64]>>>,
    seed: u32,
    /// Room for the transform to work in: real parts, imaginary parts.
    work: Vec<f64>,
    /// Data files open right now, by handle.
    files: [Option<Open>; OPEN_FILES],
    /// Loop turns left in this run; at zero the code is stopped.
    fuel: u32,
    /// How many of the script's own functions are being run, one inside the other.
    depth: u32,
    /// How deep the evaluator has called itself, as far as is known.
    frames: u32,
    /// Set when a run was stopped for looping too long, or for calling
    /// functions too deep.
    pub(crate) stuck: bool,
}

impl State {
    pub(crate) fn new(program: &Program) -> Self {
        Self {
            vars: vec![0.0; program.variables()],
            pages: (0..PAGES).map(|_| None).collect(),
            seed: 0x2545_F491,
            work: if program.transforms { vec![0.0; 2 * LARGEST_TRANSFORM] } else { Vec::new() },
            files: Default::default(),
            fuel: 0,
            depth: 0,
            frames: 0,
            stuck: false,
        }
    }

    /// Run a piece of code, allowing its loops `turns` turns in all.
    pub(crate) fn run(&mut self, program: &Program, root: u32, turns: u32) -> f64 {
        self.fuel = turns;
        self.depth = 0;
        self.frames = program.heights[root as usize];
        // Running out exactly as the code finishes is not being stuck:
        // only a turn that was asked for and refused is.
        self.eval(program, root)
    }

    /// What the array holds at `address`, for looking at it from outside.
    #[cfg(test)]
    pub(crate) fn peek(&self, address: f64) -> f64 {
        self.read(address)
    }

    #[inline]
    fn read(&self, address: f64) -> f64 {
        // Anything that is not a place in the array (negative, not a
        // number) lands outside it and reads as nothing.
        if address.is_nan() || address < -0.0001 {
            return 0.0;
        }
        let at = (address + 0.0001) as usize;
        match self.pages.get(at / PAGE) {
            Some(Some(page)) => page[at % PAGE],
            _ => 0.0,
        }
    }

    #[inline]
    fn write(&mut self, address: f64, value: f64) {
        if address.is_nan() || address < -0.0001 {
            return;
        }
        let at = (address + 0.0001) as usize;
        if let Some(page) = self.pages.get_mut(at / PAGE) {
            page.get_or_insert_with(|| vec![0.0; PAGE].into_boxed_slice())[at % PAGE] = value;
        }
    }

    fn address(&mut self, program: &Program, base: u32, index: u32) -> f64 {
        let base = self.eval(program, base);
        if index == NONE { base } else { base + self.eval(program, index) }
    }

    fn slot(&mut self, program: &Program, which: u32, index: u32) -> usize {
        let number = self.eval(program, index);
        let number = if number.is_finite() { (number + 0.0001) as usize } else { 0 };
        (if which == 0 { program.spl[number.min(63)] } else { program.slider[number.clamp(1, 64)] }) as usize
    }

    fn store(&mut self, program: &Program, target: u32, value: f64) {
        match program.nodes[target as usize] {
            Node::Var(slot) => self.vars[slot as usize] = value,
            Node::Mem(base, index) => {
                let address = self.address(program, base, index);
                self.write(address, value);
            }
            Node::Indexed(which, index) => {
                let slot = self.slot(program, which, index);
                self.vars[slot] = value;
            }
            _ => {}
        }
    }

    fn turn(&mut self) -> bool {
        if self.fuel == 0 {
            self.stuck = true;
            return false;
        }
        self.fuel -= 1;
        true
    }

    /// Pay for work that goes through `count` numbers in one go, which is
    /// not a loop turn but takes a share of the time all the same. Gives
    /// false, with the code stopped, when there is not enough left.
    fn pay(&mut self, count: usize) -> bool {
        let cost = (count >> 4).min(u32::MAX as usize) as u32;
        if cost > self.fuel {
            self.fuel = 0;
            self.stuck = true;
            return false;
        }
        self.fuel -= cost;
        true
    }

    /// Stop the code: it went deeper than it may.
    fn too_deep(&mut self) -> f64 {
        self.fuel = 0;
        self.stuck = true;
        0.0
    }

    fn eval(&mut self, program: &Program, node: u32) -> f64 {
        match program.nodes[node as usize] {
            Node::Num(value) => value,
            Node::Var(slot) => self.vars[slot as usize],
            Node::Mem(base, index) => {
                let address = self.address(program, base, index);
                self.read(address)
            }
            Node::Indexed(which, index) => {
                let slot = self.slot(program, which, index);
                self.vars[slot]
            }
            Node::Seq(start, count) => {
                let mut value = 0.0;
                for item in start..start + count {
                    value = self.eval(program, program.lists[item as usize]);
                }
                value
            }
            Node::Neg(a) => -self.eval(program, a),
            Node::Not(a) => truth(self.eval(program, a).abs() < CLOSE),
            Node::Bin(op, a, b) => {
                let a = self.eval(program, a);
                let b = self.eval(program, b);
                binary(op, a, b)
            }
            Node::AndAlso(a, b) => truth(self.eval(program, a).abs() >= CLOSE && self.eval(program, b).abs() >= CLOSE),
            Node::OrElse(a, b) => truth(self.eval(program, a).abs() >= CLOSE || self.eval(program, b).abs() >= CLOSE),
            Node::If(condition, then, otherwise) => {
                if self.eval(program, condition).abs() >= CLOSE {
                    self.eval(program, then)
                } else if otherwise != NONE {
                    self.eval(program, otherwise)
                } else {
                    0.0
                }
            }
            Node::Assign(target, value) => {
                let value = self.eval(program, value);
                self.store(program, target, value);
                value
            }
            Node::OpAssign(op, target, value) => {
                let change = self.eval(program, value);
                // The place is worked out once: `a[n += 1] += 5` moves `n` once.
                match program.nodes[target as usize] {
                    Node::Var(slot) => {
                        let value = binary(op, self.vars[slot as usize], change);
                        self.vars[slot as usize] = value;
                        value
                    }
                    Node::Mem(base, index) => {
                        let address = self.address(program, base, index);
                        let value = binary(op, self.read(address), change);
                        self.write(address, value);
                        value
                    }
                    Node::Indexed(which, index) => {
                        let slot = self.slot(program, which, index);
                        let value = binary(op, self.vars[slot], change);
                        self.vars[slot] = value;
                        value
                    }
                    _ => 0.0,
                }
            }
            Node::Loop(count, body) => {
                let count = self.eval(program, count);
                let count = if count.is_finite() && count >= 1.0 { (count as u32).min(LOOP_LIMIT) } else { 0 };
                for _ in 0..count {
                    if !self.turn() {
                        break;
                    }
                    self.eval(program, body);
                }
                0.0
            }
            Node::Repeat(body) => {
                let mut turns = 0;
                while turns < LOOP_LIMIT && self.turn() && self.eval(program, body).abs() >= CLOSE {
                    turns += 1;
                }
                0.0
            }
            Node::While(condition, body) => {
                let mut turns = 0;
                while turns < LOOP_LIMIT && self.turn() && self.eval(program, condition).abs() >= CLOSE {
                    self.eval(program, body);
                    turns += 1;
                }
                0.0
            }
            Node::Call1(function, a) => {
                let a = self.eval(program, a);
                if function == Fn1::Rand {
                    // A small generator of its own: quick, and the same on every machine.
                    self.seed ^= self.seed << 13;
                    self.seed ^= self.seed >> 17;
                    self.seed ^= self.seed << 5;
                    self.seed as f64 / 4_294_967_296.0 * if a.abs() < CLOSE { 1.0 } else { a }
                } else {
                    math(function, a)
                }
            }
            Node::Call2(function, a, b) => {
                let a = self.eval(program, a);
                let b = self.eval(program, b);
                math2(function, a, b)
            }
            Node::Memset(to, value, length) => {
                let to = self.eval(program, to);
                let value = self.eval(program, value);
                let length = self.eval(program, length);
                self.memset(to, value, length)
            }
            Node::Memcpy(to, from, length) => {
                let to = self.eval(program, to);
                let from = self.eval(program, from);
                let length = self.eval(program, length);
                self.memcpy(to, from, length)
            }
            Node::User(number, start, count) => self.call(program, number, start, count),
            Node::Fft(inverse, at, size) => {
                let at = self.eval(program, at);
                let size = self.eval(program, size);
                self.fft(inverse, at, size)
            }
            Node::Convolve(to, with, size) => {
                let to = self.eval(program, to);
                let with = self.eval(program, with);
                let size = self.eval(program, size);
                self.convolve(to, with, size)
            }
            Node::Mdct(inverse, at, size) => {
                let at = self.eval(program, at);
                let size = self.eval(program, size);
                self.mdct(inverse, at, size)
            }
            Node::FileOpen(folder, value) => {
                let value = self.eval(program, value);
                self.file_open(program, folder, value)
            }
            Node::File(op, start, _) => self.file(program, op, start),
            Node::Clock => {
                static START: LazyLock<Instant> = LazyLock::new(Instant::now);
                START.elapsed().as_secs_f64()
            }
        }
    }

    // The rarer nodes are kept out of `eval` itself, so that each of its
    // calls on the stack takes up less room.

    /// A script's own function. Not past the depth it may go to.
    #[inline(never)]
    fn call(&mut self, program: &Program, number: u32, start: u32, count: u32) -> f64 {
        let function = &program.functions[number as usize];
        // All arguments first, then into the parameters: an argument
        // may itself mention a parameter.
        let mut values = [0.0f64; MAX_ARGUMENTS];
        for (index, value) in values.iter_mut().enumerate().take((count as usize).min(MAX_ARGUMENTS)) {
            *value = self.eval(program, program.lists[start as usize + index]);
        }
        for (slot, value) in function.params.iter().zip(values) {
            self.vars[*slot as usize] = value;
        }
        if function.body == NONE || !self.turn() {
            return 0.0;
        }
        if self.depth >= MAX_CALL_DEPTH || self.frames + function.height > MAX_FRAMES {
            return self.too_deep();
        }
        self.depth += 1;
        self.frames += function.height;
        let value = self.eval(program, function.body);
        self.depth -= 1;
        self.frames -= function.height;
        value
    }

    #[inline(never)]
    fn memset(&mut self, to: f64, value: f64, length: f64) -> f64 {
        if to.is_finite() && length.is_finite() {
            let length = (length.max(0.0) as usize).min(PAGE * PAGES);
            if !self.pay(length) {
                return to;
            }
            for offset in 0..length {
                // Zeroes over memory never touched are already there.
                if value != 0.0 || self.read(to + offset as f64) != 0.0 {
                    self.write(to + offset as f64, value);
                }
            }
        }
        to
    }

    #[inline(never)]
    fn memcpy(&mut self, to: f64, from: f64, length: f64) -> f64 {
        if to.is_finite() && from.is_finite() && length.is_finite() {
            let length = (length.max(0.0) as usize).min(PAGE * PAGES);
            if !self.pay(length) {
                return to;
            }
            // In whichever direction keeps overlapping ranges whole.
            if to <= from {
                for offset in 0..length {
                    let value = self.read(from + offset as f64);
                    self.write(to + offset as f64, value);
                }
            } else {
                for offset in (0..length).rev() {
                    let value = self.read(from + offset as f64);
                    self.write(to + offset as f64, value);
                }
            }
        }
        to
    }

    #[inline(never)]
    fn fft(&mut self, inverse: bool, at: f64, size: f64) -> f64 {
        let size = if size.is_finite() { size as usize } else { 0 };
        if at.is_finite() && at >= 0.0 && size.is_power_of_two() && (16..=LARGEST_TRANSFORM).contains(&size) && self.work.len() >= 2 * size && self.pay(size) {
            let mut work = std::mem::take(&mut self.work);
            let (real, imaginary) = work.split_at_mut(LARGEST_TRANSFORM);
            for index in 0..size {
                real[index] = self.read(at + (2 * index) as f64);
                imaginary[index] = self.read(at + (2 * index + 1) as f64);
            }
            transform(&mut real[..size], &mut imaginary[..size], inverse);
            for index in 0..size {
                self.write(at + (2 * index) as f64, real[index]);
                self.write(at + (2 * index + 1) as f64, imaginary[index]);
            }
            self.work = work;
        }
        at
    }

    /// The modified cosine transform of `size` numbers at `at`, windowed:
    /// there, `size` numbers in and the first half of them replaced by
    /// `size / 2` coefficients; back, `size / 2` coefficients in and `size`
    /// numbers out. The window is a sine, applied both ways, so halves of
    /// neighbouring blocks added together give back what went in.
    #[inline(never)]
    fn mdct(&mut self, inverse: bool, at: f64, size: f64) -> f64 {
        let size = if size.is_finite() { size as usize } else { 0 };
        if !(at.is_finite() && at >= 0.0 && size.is_power_of_two() && MDCT_SIZES.contains(&size) && self.work.len() >= 2 * size && self.pay(4 * size)) {
            return at;
        }
        let mut work = std::mem::take(&mut self.work);
        let (values, rest) = work.split_at_mut(size);
        let (real, imaginary) = rest.split_at_mut(size / 4);
        let window = |n: usize| (std::f64::consts::PI * (n as f64 + 0.5) / size as f64).sin();
        let half = size / 2;
        if inverse {
            for (k, value) in values[..half].iter_mut().enumerate() {
                *value = self.read(at + k as f64);
            }
            dct4(&mut values[..half], real, &mut imaginary[..size / 4]);
            // Unfolded back to the whole block: (v2, -v2 reversed, -v1 reversed,
            // -v1), scaled so that with the window applied twice the halves of
            // neighbouring blocks add up to what went in.
            let quarter = size / 4;
            let scale = 2.0 / half as f64;
            for n in 0..size {
                let value = match n / quarter {
                    0 => values[quarter + n],
                    1 => -values[half - 1 - (n - quarter)],
                    2 => -values[quarter - 1 - (n - half)],
                    _ => -values[n - 3 * quarter],
                };
                self.write(at + n as f64, value * scale * window(n));
            }
        } else {
            let quarter = size / 4;
            let input = |state: &Self, n: usize| state.read(at + n as f64) * window(n);
            // Folded to half the length: (-c reversed - d, a - b reversed),
            // for the block's quarters a, b, c, d.
            for n in 0..quarter {
                values[n] = -input(self, 3 * quarter - 1 - n) - input(self, 3 * quarter + n);
                values[quarter + n] = input(self, n) - input(self, half - 1 - n);
            }
            dct4(&mut values[..half], real, &mut imaginary[..size / 4]);
            for (k, value) in values[..half].iter().enumerate() {
                self.write(at + k as f64, *value);
            }
        }
        self.work = work;
        at
    }

    /// Open the file at position `value` of slider folder `folder`; gives
    /// its handle, or -1.
    #[inline(never)]
    fn file_open(&mut self, program: &Program, folder: u32, value: f64) -> f64 {
        let Some((_, files)) = program.folders.get(folder as usize) else { return -1.0 };
        let index = if value.is_finite() && value >= -0.5 { (value + 0.5) as usize } else { return -1.0 };
        let (Some(file), Some(handle)) = (files.get(index), self.files.iter().position(Option::is_none)) else { return -1.0 };
        self.files[handle] = Some(Open { file: file.clone(), mode: Mode::Raw, at: 0 });
        handle as f64
    }

    #[inline(never)]
    fn file(&mut self, program: &Program, op: FileOp, start: u32) -> f64 {
        let argument = |index: u32| program.lists[(start + index) as usize];
        let handle = self.eval(program, argument(0));
        let handle = if handle.is_finite() && handle >= -0.5 { (handle + 0.5) as usize } else { usize::MAX };
        if handle >= OPEN_FILES || self.files[handle].is_none() {
            return if op == FileOp::Avail { -1.0 } else { 0.0 };
        }
        match op {
            FileOp::Close => {
                // The file itself stays with the program: nothing is freed here.
                self.files[handle] = None;
                0.0
            }
            FileOp::Avail => self.files[handle].as_ref().map_or(0.0, |open| match open.mode {
                Mode::Text => truth(open.left() > 0),
                _ => open.left() as f64,
            }),
            FileOp::Text => {
                let open = self.files[handle].as_mut().expect("checked above");
                let is_text = open.file.text.is_some();
                if is_text {
                    (open.mode, open.at) = (Mode::Text, 0);
                }
                truth(is_text)
            }
            FileOp::Riff => {
                let open = self.files[handle].as_mut().expect("checked above");
                let (channels, rate) = open.file.riff.as_ref().map_or((0, 0), |(_, channels, rate)| (*channels, *rate));
                if channels > 0 {
                    (open.mode, open.at) = (Mode::Riff, 0);
                }
                self.store(program, argument(1), channels as f64);
                self.store(program, argument(2), rate as f64);
                handle as f64
            }
            FileOp::Var => {
                let open = self.files[handle].as_mut().expect("checked above");
                let value = open.values().get(open.at).copied();
                open.at += usize::from(value.is_some());
                self.store(program, argument(1), value.unwrap_or(0.0));
                truth(value.is_some())
            }
            FileOp::Mem => {
                let to = self.eval(program, argument(1));
                let length = self.eval(program, argument(2));
                if !to.is_finite() || !length.is_finite() || length < 1.0 {
                    return 0.0;
                }
                let wanted = (length as usize).min(PAGE * PAGES);
                let Some(open) = self.files[handle].take() else { return 0.0 };
                let length = wanted.min(open.left());
                let read = if self.pay(length) {
                    for (offset, value) in open.values()[open.at..open.at + length].iter().enumerate() {
                        self.write(to + offset as f64, *value);
                    }
                    length
                } else {
                    0
                };
                self.files[handle] = Some(Open { at: open.at + read, ..open });
                read as f64
            }
        }
    }

    #[inline(never)]
    fn convolve(&mut self, to: f64, with: f64, size: f64) -> f64 {
        if to.is_finite() && with.is_finite() && size.is_finite() {
            let size = (size.max(0.0) as usize).min(LARGEST_TRANSFORM);
            if !self.pay(4 * size) {
                return to;
            }
            for index in 0..size {
                let (a, b) = (self.read(to + (2 * index) as f64), self.read(to + (2 * index + 1) as f64));
                let (c, d) = (self.read(with + (2 * index) as f64), self.read(with + (2 * index + 1) as f64));
                self.write(to + (2 * index) as f64, a * c - b * d);
                self.write(to + (2 * index + 1) as f64, a * d + b * c);
            }
        }
        to
    }
}

/// What the language's built-in functions of one number give. (`rand` needs
/// the state and is done by the caller.)
fn math(function: Fn1, a: f64) -> f64 {
    match function {
        Fn1::Sin => a.sin(),
        Fn1::Cos => a.cos(),
        Fn1::Tan => a.tan(),
        Fn1::Asin => a.asin(),
        Fn1::Acos => a.acos(),
        Fn1::Atan => a.atan(),
        Fn1::Sqr => a * a,
        Fn1::Sqrt => a.abs().sqrt(),
        Fn1::Exp => a.exp(),
        Fn1::Log => a.ln(),
        Fn1::Log10 => a.log10(),
        Fn1::Abs => a.abs(),
        Fn1::Sign => {
            if a > 0.0 {
                1.0
            } else if a < 0.0 {
                -1.0
            } else {
                0.0
            }
        }
        Fn1::Floor => a.floor(),
        Fn1::Ceil => a.ceil(),
        Fn1::InvSqrt => 1.0 / a.sqrt(),
        Fn1::Rand | Fn1::Nothing => 0.0,
        Fn1::NoChange => -1.0,
    }
}

/// The type-IV cosine transform of `values` (an even number of them), in
/// place, unscaled: `X[k] = sum of v[n] cos(pi / M (n + 1/2)(k + 1/2))`.
/// Done as a complex transform of half the length: pairs of the values
/// (one from each end) are turned a little, transformed, and turned again;
/// the real and imaginary parts are then the even and the odd results
/// from either end. `real` and `imaginary` are room of `values.len() / 2`.
fn dct4(values: &mut [f64], real: &mut [f64], imaginary: &mut [f64]) {
    let m = values.len();
    let half = m / 2;
    let (real, imaginary) = (&mut real[..half], &mut imaginary[..half]);
    let pi = std::f64::consts::PI;
    for n in 0..half {
        let (a, b) = (values[2 * n], values[m - 1 - 2 * n]);
        let (cos, sin) = ((pi * (4 * n + 1) as f64 / (4 * m) as f64).cos(), (pi * (4 * n + 1) as f64 / (4 * m) as f64).sin());
        // (a + ib)(cos - i sin)
        real[n] = a * cos + b * sin;
        imaginary[n] = b * cos - a * sin;
    }
    transform(real, imaginary, false);
    for k in 0..half {
        let (cos, sin) = ((pi * k as f64 / m as f64).cos(), (pi * k as f64 / m as f64).sin());
        let (re, im) = (real[k] * cos + imaginary[k] * sin, imaginary[k] * cos - real[k] * sin);
        values[2 * k] = re;
        values[m - 1 - 2 * k] = -im;
    }
}

fn math2(function: Fn2, a: f64, b: f64) -> f64 {
    match function {
        Fn2::Atan2 => a.atan2(b),
        Fn2::Pow => a.powf(b),
        Fn2::Min => {
            if a < b {
                a
            } else {
                b
            }
        }
        Fn2::Max => {
            if a > b {
                a
            } else {
                b
            }
        }
    }
}

/// The discrete Fourier transform of `real + i·imaginary`, in place, with
/// the result in plain order and no scaling in either direction (there and
/// back multiplies by the length, as the language's own transform does).
fn transform(real: &mut [f64], imaginary: &mut [f64], inverse: bool) {
    let size = real.len();
    // Swap every value with the one whose index has the bits reversed.
    let bits = size.trailing_zeros();
    for index in 0..size {
        let other = index.reverse_bits() >> (usize::BITS - bits);
        if other > index {
            real.swap(index, other);
            imaginary.swap(index, other);
        }
    }
    let sign = if inverse { 1.0 } else { -1.0 };
    let mut span = 2;
    while span <= size {
        let angle = sign * std::f64::consts::TAU / span as f64;
        let (step_real, step_imaginary) = (angle.cos(), angle.sin());
        for start in (0..size).step_by(span) {
            let (mut turn_real, mut turn_imaginary) = (1.0f64, 0.0f64);
            for offset in 0..span / 2 {
                let (low, high) = (start + offset, start + offset + span / 2);
                let part_real = real[high] * turn_real - imaginary[high] * turn_imaginary;
                let part_imaginary = real[high] * turn_imaginary + imaginary[high] * turn_real;
                real[high] = real[low] - part_real;
                imaginary[high] = imaginary[low] - part_imaginary;
                real[low] += part_real;
                imaginary[low] += part_imaginary;
                (turn_real, turn_imaginary) =
                    (turn_real * step_real - turn_imaginary * step_imaginary, turn_real * step_imaginary + turn_imaginary * step_real);
            }
        }
        span *= 2;
    }
}

#[inline]
fn truth(value: bool) -> f64 {
    if value { 1.0 } else { 0.0 }
}

/// A number as the whole number the bit operations work on.
#[inline]
fn whole(value: f64) -> i64 {
    if value.is_finite() { (value + 0.00001f64.copysign(value)) as i64 } else { 0 }
}

#[inline]
fn binary(op: Bin, a: f64, b: f64) -> f64 {
    match op {
        Bin::Add => a + b,
        Bin::Sub => a - b,
        Bin::Mul => a * b,
        Bin::Div => {
            if b == 0.0 {
                0.0
            } else {
                a / b
            }
        }
        Bin::Mod => {
            let (a, b) = (whole(a), whole(b));
            // Wrapping, because the smallest number over -1 is more than a number can hold.
            if b == 0 { 0.0 } else { a.wrapping_rem(b) as f64 }
        }
        Bin::Pow => a.powf(b),
        Bin::Shl => whole(a).wrapping_shl(whole(b).clamp(0, 63) as u32) as f64,
        Bin::Shr => whole(a).wrapping_shr(whole(b).clamp(0, 63) as u32) as f64,
        Bin::Or => (whole(a) | whole(b)) as f64,
        Bin::And => (whole(a) & whole(b)) as f64,
        Bin::Xor => (whole(a) ^ whole(b)) as f64,
        Bin::Eq => truth((a - b).abs() < CLOSE),
        Bin::Ne => truth((a - b).abs() >= CLOSE),
        Bin::Exact => truth(a == b),
        Bin::NotExact => truth(a != b),
        Bin::Lt => truth(a < b),
        Bin::Gt => truth(a > b),
        Bin::Le => truth(a <= b),
        Bin::Ge => truth(a >= b),
    }
}

/// What the tests of this and the next module make up their input from: a
/// small generator of its own, so that a failure can be had again.
#[cfg(test)]
pub(crate) mod made_up {
    pub(crate) struct Dice(pub(crate) u64);

    impl Dice {
        pub(crate) fn next(&mut self) -> u64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            self.0.wrapping_mul(0x2545_F491_4F6C_DD1D) >> 11
        }

        pub(crate) fn below(&mut self, count: usize) -> usize {
            (self.next() % count as u64) as usize
        }

        pub(crate) fn pick<'a>(&mut self, from: &[&'a str]) -> &'a str {
            from[self.below(from.len())]
        }
    }

    /// Pieces of the language and of what could go wrong with it.
    const PIECES: &[&str] = &[
        "(", ")", "[", "]", ";", ",", "+", "-", "*", "/", "%", "^", "|", "&", "~", "!", "<", ">", "=", "?", ":", "==", "===", "!=", "<=", ">=", "&&", "||", "<<",
        ">>", "+=", "-=", "*=", "/=", "%=", "^=", "|=", "&=", "~=", "x", "y", "a.b", "buf", "spl0", "slider1", "spl", "slider", "loop", "while", "memset",
        "memcpy", "fft", "ifft", "fft_permute", "convolve_c", "function", "local", "static", "global", "instance", "f", "g", "sin", "min", "max", "rand", "sqrt",
        "pow", "0", "1", "2", "0.5", "1e999", "1e-999", "99999999999999999999", "-9223372036854775808", "0x", "0xFFFFFFFFFFFFFFFFFF", "0x7FFFFFFFFFFFFFFF",
        "$", "$'", "$'a'", "$~", "$~99", "$~8", "$x", "$xZ", "$pi", "$e", "$phi", "/*", "*/", "//", "\n", "\"", "#", "é", "日本語", "\u{1F600}", "\0", "[]", "()",
        "1000[", "$e1", ".", "..", "1.2.3", "desc:", "@sample", "slider1:", "<", "{", "}",
    ];

    /// Text that is a muddle of the pieces or of anything at all.
    pub(crate) fn garbage(dice: &mut Dice) -> String {
        let mut text = String::new();
        match dice.below(6) {
            0 => {
                // Any characters, not only those that mean something.
                for _ in 0..dice.below(60) {
                    text.push(match dice.below(3) {
                        0 => (32 + dice.below(95)) as u8 as char,
                        1 => dice.below(256) as u8 as char,
                        _ => char::from_u32(dice.below(0x30000) as u32).unwrap_or('?'),
                    });
                }
            }
            _ => {
                for _ in 0..dice.below(40) {
                    text.push_str(dice.pick(PIECES));
                    if dice.below(3) > 0 {
                        text.push(' ');
                    }
                }
            }
        }
        text
    }

    /// Code that is well formed, and does all it can to go wrong while running.
    pub(crate) fn expression(dice: &mut Dice, depth: u32) -> String {
        const LEAVES: &[&str] = &["0", "1", "-1", "0.5", "1e300", "-1e300", "1e999", "(0*1e999)", "9223372036854775807", "x", "y", "z", "buf", "spl0", "slider1", "$pi"];
        const BINARY: &[&str] = &["+", "-", "*", "/", "%", "^", "|", "&", "~", "<<", ">>", "==", "!=", "===", "!==", "<", ">", "<=", ">=", "&&", "||"];
        const ONE: &[&str] = &["sin", "cos", "tan", "asin", "acos", "atan", "sqr", "sqrt", "exp", "log", "log10", "abs", "sign", "rand", "floor", "ceil", "invsqrt"];
        const TWO: &[&str] = &["atan2", "pow", "min", "max"];
        const THREE: &[&str] = &["memset", "memcpy", "convolve_c"];
        const TARGETS: &[&str] = &["x", "y", "z", "buf[x]", "0[y]", "spl(x)", "slider(y)"];
        const ASSIGN: &[&str] = &["=", "+=", "-=", "*=", "/=", "%=", "^=", "|=", "&=", "~="];
        if depth == 0 {
            return dice.pick(LEAVES).to_owned();
        }
        let next = |dice: &mut Dice| expression(dice, depth - 1);
        match dice.below(16) {
            0..=2 => dice.pick(LEAVES).to_owned(),
            3 | 4 => format!("{} {} {}", next(dice), dice.pick(BINARY), next(dice)),
            5 => format!("{}({})", "-!+".chars().nth(dice.below(3)).unwrap(), next(dice)),
            6 => format!("({})", next(dice)),
            7 => format!("{}({})", dice.pick(ONE), next(dice)),
            8 => format!("{}({}, {})", dice.pick(TWO), next(dice), next(dice)),
            9 => format!("({})[{}]", next(dice), next(dice)),
            10 => format!("{} {} {}", dice.pick(TARGETS), dice.pick(ASSIGN), next(dice)),
            11 => format!("({} ? {} : {})", next(dice), next(dice), next(dice)),
            12 => format!("loop({}, {})", next(dice), next(dice)),
            13 => format!("{}({}, {}, {})", dice.pick(THREE), next(dice), next(dice), next(dice)),
            14 => format!("{}({}, {})", dice.pick(&["fft", "ifft"]), next(dice), next(dice)),
            _ => format!("{}; f({}, {})", next(dice), next(dice), next(dice)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::made_up::*;
    use super::*;

    /// Run a piece of code and give its value and the state it left.
    fn run(code: &str) -> (f64, Program, State) {
        let mut program = Program::new();
        let root = program.compile(code).unwrap_or_else(|error| panic!("{code}: {error}"));
        let mut state = State::new(&program);
        let value = state.run(&program, root, 1 << 22);
        (value, program, state)
    }

    fn value(code: &str) -> f64 {
        run(code).0
    }

    fn var(code: &str, name: &str) -> f64 {
        let (_, mut program, state) = run(code);
        let slot = program.variable(name);
        state.vars.get(slot as usize).copied().unwrap_or(0.0)
    }

    #[test]
    fn arithmetic_binds_as_the_language_says() {
        assert_eq!(value("1 + 2 * 3"), 7.0);
        assert_eq!(value("(1 + 2) * 3"), 9.0);
        assert_eq!(value("2 ^ 3 * 2"), 16.0);
        assert_eq!(value("2 * 3 ^ 2"), 18.0);
        assert_eq!(value("10 - 4 - 3"), 3.0);
        assert_eq!(value("7 % 4 * 2"), 6.0);
        assert_eq!(value("-2 ^ 2"), 4.0);
        assert_eq!(value("1 << 4 | 1"), 17.0);
        assert_eq!(value("6 & 3"), 2.0);
        assert_eq!(value("6 ~ 3"), 5.0);
        assert_eq!(value("5 / 0"), 0.0);
        assert_eq!(value("$x10 + 0x10 + $'A'"), 97.0);
        assert!((value("$pi") - std::f64::consts::PI).abs() < 1e-15);
        assert_eq!(value("1.5e2 + .5"), 150.5);
        assert_eq!(value("$~8"), 255.0);
    }

    #[test]
    fn comparisons_and_choices() {
        assert_eq!(value("1 == 1.000001"), 1.0);
        assert_eq!(value("1 === 1.000001"), 0.0);
        assert_eq!(value("3 > 2 && 2 > 1"), 1.0);
        assert_eq!(value("0 || 0.000001"), 0.0);
        assert_eq!(value("!0"), 1.0);
        assert_eq!(value("2 > 1 ? 10 : 20"), 10.0);
        assert_eq!(value("2 < 1 ? 10 : 20"), 20.0);
        assert_eq!(value("2 < 1 ? 10"), 0.0);
        assert_eq!(value("x = 5; x > 3 ? (y = 1; z = 2;) : (y = 9;); y + z"), 3.0);
        // The side not taken is not run.
        assert_eq!(var("1 ? a = 1 : b = 1;", "b"), 0.0);
        assert_eq!(var("0 && (c = 1); 1 || (c = 2);", "c"), 0.0);
        // An assignment takes the value right before it as its target.
        assert_eq!(value("p = 5; n = 3; p >= n && p = 0; p"), 0.0);
        assert_eq!(value("p = 2; n = 3; p >= n && p = 0; p"), 2.0);
        assert_eq!(value("a = 1 + b = 2; a * 10 + b"), 32.0);
        assert_eq!(value("x = 3 > 2 ? 7 : 9; x"), 7.0);
        // Nested choices, as effects write their option lists.
        assert_eq!(value("s = 2; (s==0 ? 4 : (s==1 ? 8 : (s == 2 ? 12 : 20)))"), 12.0);
    }

    #[test]
    fn variables_assignments_and_names() {
        assert_eq!(value("a = 3; b = a * 2; a += b; a"), 9.0);
        assert_eq!(value("Gain = 2; GAIN * gain"), 4.0);
        assert_eq!(value("a.b = 4; a.b ^= 2; a.b"), 16.0);
        assert_eq!(value("a = b = 7; a + b"), 14.0);
        assert_eq!(value("x = 10; x -= 3; x *= 2; x /= 7; x %= 3; x"), 2.0);
        assert_eq!(value("x = 6; x |= 1; x &= 5; x"), 5.0);
        assert_eq!(value("/* nothing */ // at all\n"), 0.0);
        assert_eq!(value(";;; 4;;"), 4.0);
    }

    #[test]
    fn the_array_and_its_helpers() {
        assert_eq!(value("buf = 1000; buf[3] = 5; buf[3] + buf[4]"), 5.0);
        assert_eq!(value("1000[] = 2; 1000[0]"), 2.0);
        assert_eq!(value("b = 70000; i = 0; loop(10, b[i] = i; i += 1;); b[9] + b[2]"), 11.0);
        assert_eq!(value("memset(50, 3, 4); 50[0] + 50[3] + 50[4]"), 6.0);
        assert_eq!(
            value("10[0] = 1; 10[1] = 2; 10[2] = 3; memcpy(11, 10, 3); 11[0] + 11[1] * 10 + 11[2] * 100 + 13[0] * 1000"),
            3321.0
        );
        // Far outside the array: reads give nothing, writes do nothing.
        assert_eq!(value("x = 1e12; x[0] = 5; x[0] + (-5)[0]"), 0.0);
        assert_eq!(value("spl(1) = 0.5; spl1 + slider(3)"), 0.5);
        assert_eq!(value("freembuf(100); sliderchange(slider1); 3"), 3.0);
    }

    #[test]
    fn loops_stop() {
        assert_eq!(value("n = 0; loop(5, n += 2); n"), 10.0);
        assert_eq!(value("n = 0; while(n += 1; n < 7;); n"), 7.0);
        assert_eq!(value("n = 0; while (n < 4) ( n += 1; ); n"), 4.0);
        assert_eq!(value("n = 0; loop(0, n = 9); loop(-3, n = 9); n"), 0.0);
        // A loop that never ends is cut off and reported.
        let mut program = Program::new();
        let root = program.compile("while(1);").unwrap();
        let mut state = State::new(&program);
        state.run(&program, root, 1000);
        assert!(state.stuck);
        let (_, _, state) = run("loop(10, 1);");
        assert!(!state.stuck);
    }

    #[test]
    fn functions_built_in_and_the_script_s_own() {
        assert!((value("sin($pi / 2) + cos(0) + sqrt(16) + abs(-2) + min(3, 4) + max(3, 4)") - 15.0).abs() < 1e-12);
        assert!((value("exp(log(5)) + log10(1000) + floor(2.7) + ceil(2.2) + sign(-4) + sqr(3) + pow(2, 5)") - 53.0).abs() < 1e-9);
        assert!((value("atan2(1, 1) * 4") - std::f64::consts::PI).abs() < 1e-12);
        let random = value("rand(10)");
        assert!((0.0..10.0).contains(&random));
        assert_eq!(value("function twice(x) ( x * 2 ); function add(a, b) local(t) ( t = a + b; t ); add(twice(4), 1)"), 9.0);
        // A function's own names do not disturb the script's.
        assert_eq!(value("x = 100; function f(x) ( x + 1 ); f(1) + x"), 102.0);
        assert!(Program::new().compile("mdct(0, 512)").is_ok());
        // No timeline: no slider is ever about to change.
        assert_eq!(value("slider_next_chg(1, x)"), -1.0);
        // A clock in seconds, that moves.
        let earlier = value("time_precise()");
        std::thread::sleep(std::time::Duration::from_millis(2));
        let later = value("time_precise()");
        assert!(later - earlier >= 0.0015, "{earlier} {later}");
        assert!(Program::new().compile("a = \"text\"").is_err());
        assert!(Program::new().compile("3 = 4").is_err());
        assert!(Program::new().compile("(1 + ").is_err());
        assert!(Program::new().compile("min(1)").is_err());
    }

    #[test]
    fn the_transform_goes_there_and_back() {
        // One cycle of a cosine in 64 points: all of it lands in bins 1 and 63.
        let code = "i = 0; loop(64, 0[i * 2] = cos(2 * $pi * i / 64); i += 1;);
            fft(0, 64); fft_permute(0, 64);
            there = 0[2]; elsewhere = abs(0[6]) + abs(0[7]) + abs(0[0]); mirror = 0[126];
            fft_ipermute(0, 64); ifft(0, 64);
            back = 0[2 * 5] / 64 - cos(2 * $pi * 5 / 64);";
        assert!((var(code, "there") - 32.0).abs() < 1e-9);
        assert!((var(code, "mirror") - 32.0).abs() < 1e-9);
        assert!(var(code, "elsewhere").abs() < 1e-9);
        assert!(var(code, "back").abs() < 1e-12);
        // Pairs multiplied as complex numbers: (1 + 2i)(3 + 4i) = -5 + 10i.
        assert_eq!(value("0[0] = 1; 0[1] = 2; 100[0] = 3; 100[1] = 4; convolve_c(0, 100, 1); 0[0] * 100 + 0[1]"), -490.0);
        // A size that is no size does nothing and breaks nothing.
        assert_eq!(value("0[0] = 5; fft(0, 100); fft(0, 1e9); fft(-5, 64); 0[0]"), 5.0);
    }

    #[test]
    fn the_fast_cosine_transform_is_the_slow_one() {
        for size in [8usize, 32, 256] {
            let input: Vec<f64> = (0..size).map(|n| ((n * 37 % 11) as f64 - 5.0) * 0.1 + (n as f64 * 0.3).sin()).collect();
            let mut fast = input.clone();
            let (mut real, mut imaginary) = (vec![0.0; size / 2], vec![0.0; size / 2]);
            dct4(&mut fast, &mut real, &mut imaginary);
            for (k, got) in fast.iter().enumerate() {
                let slow: f64 = input
                    .iter()
                    .enumerate()
                    .map(|(n, v)| v * (std::f64::consts::PI / size as f64 * (n as f64 + 0.5) * (k as f64 + 0.5)).cos())
                    .sum();
                assert!((got - slow).abs() < 1e-9, "{size}, {k}: {got} against {slow}");
            }
        }
    }

    #[test]
    fn the_modified_cosine_transform_gives_back_what_went_in() {
        // Blocks of `size` overlapping by half, each there and back, the
        // halves added: the signal comes back whole, as the windows of
        // neighbouring blocks add up to one.
        let mut program = Program::new();
        let size = 256usize;
        let root = program.compile(&format!("mdct(0, {size}); imdct(0, {size});")).unwrap();
        let mut state = State::new(&program);
        let signal: Vec<f64> = (0..size * 8).map(|n| (n as f64 * 0.05).sin() + ((n * 7) % 13) as f64 * 0.01).collect();
        let mut out = vec![0.0f64; signal.len() + size];
        let half = size / 2;
        for start in (0..signal.len() - size).step_by(half) {
            for n in 0..size {
                state.write(n as f64, signal[start + n]);
            }
            state.run(&program, root, 1 << 20);
            for (n, value) in out[start..start + size].iter_mut().enumerate() {
                *value += state.read(n as f64);
            }
        }
        for n in half..signal.len() - size {
            assert!((out[n] - signal[n]).abs() < 1e-9, "{n}: {} against {}", out[n], signal[n]);
        }
        // There, the coefficients of a steady tone gather in a few places.
        let mut program = Program::new();
        let root = program.compile("i = 0; loop(512, i[0] = sin(i * 2 * $pi * 40.5 / 512); i += 1); mdct(0, 512);").unwrap();
        let mut state = State::new(&program);
        state.run(&program, root, 1 << 20);
        let coefficients: Vec<f64> = (0..256).map(|k| state.read(k as f64).abs()).collect();
        let loudest = (0..256).max_by(|a, b| coefficients[*a].total_cmp(&coefficients[*b])).unwrap();
        assert!((loudest as i32 - 40).abs() <= 1, "{loudest}");
        // Sizes it does not come in change nothing.
        assert_eq!(value("0[0] = 5; mdct(0, 100); mdct(0, 8192); imdct(-3, 256); 0[0]"), 5.0);
    }

    /// Run on a thread with the stack of a small one, as the audio thread may have.
    fn on_small_stack(work: impl FnOnce() + Send + 'static) {
        std::thread::Builder::new().stack_size(1 << 20).spawn(work).unwrap().join().unwrap();
    }

    #[test]
    fn a_function_that_calls_itself_is_stopped() {
        on_small_stack(|| {
            let mut program = Program::new();
            let root = program.compile("function f(x) ( f(x) ); f(1)").unwrap();
            let mut state = State::new(&program);
            assert_eq!(state.run(&program, root, 1 << 24), 0.0);
            assert!(state.stuck);
            // Even if it calls itself twice over, and never gets to loop.
            let root = program.compile("function g(x) ( g(x) + g(x + 1) ); g(1)").unwrap();
            let mut state = State::new(&program);
            state.run(&program, root, u32::MAX);
            assert!(state.stuck);
        });
    }

    #[test]
    fn functions_calling_functions_are_held_to_a_depth() {
        // A functions can only call those defined before it (or itself), so
        // the closest to calling each other in a ring is a long chain.
        let chain = |length: usize| {
            let mut code = String::from("function c0(x) ( x + 1 );");
            for number in 1..length {
                code += &format!("function c{number}(x) ( c{}(x) + 1 );", number - 1);
            }
            format!("{code} c{}(0)", length - 1)
        };
        let (value, _, state) = run(&chain(20));
        assert_eq!((value, state.stuck), (20.0, false));
        let (_, _, state) = run(&chain(200));
        assert!(state.stuck);
        // Defining a name again does not make a ring of it.
        let (value, _, state) = run("function f(x) ( x ); function g(x) ( f(x) ); function f(x) ( g(x) + 1 ); f(5)");
        assert_eq!((value, state.stuck), (6.0, false));
        // Tall bodies calling each other would use more stack than the depth alone says.
        on_small_stack(|| {
            let sum = vec!["x"; 200].join(" + ");
            let mut code = format!("function t0(x) ( {sum} );");
            for number in 1..60 {
                code += &format!("function t{number}(x) ( ({sum}) + t{}(x) );", number - 1);
            }
            code += "t59(1)";
            let (_, _, state) = run(&code);
            assert!(state.stuck);
        });
    }

    #[test]
    fn nesting_that_is_too_deep_is_refused_not_run_into() {
        on_small_stack(|| {
            let many = 20_000;
            let bad = [
                "(".repeat(many),
                format!("{}1{}", "(".repeat(many), ")".repeat(many)),
                format!("{}1", "-".repeat(many)),
                format!("{}x", "!".repeat(many)),
                format!("{}x", "+".repeat(many)),
                format!("x{}", "[".repeat(many)),
                format!("x{}", "[0]".repeat(many)),
                format!("{}x{}", "x[".repeat(many), "]".repeat(many)),
                format!("{}x", "x = ".repeat(many)),
                format!("{}x", "1 ? 2 : ".repeat(many)),
                format!("f({}", "f(".repeat(many)),
                vec!["x"; many].join(" + "),
                vec!["x"; many].join(" ; "),
            ];
            for code in &bad {
                let result = Program::new().compile(code);
                if code.contains(';') {
                    // Long, but not deep.
                    assert!(result.is_ok());
                } else {
                    assert!(result.is_err(), "{}", &code[..20]);
                }
            }
            // What effects really write is far from the limit.
            assert!(Program::new().compile(&format!("{}x{}", "(".repeat(60), ")".repeat(60))).is_ok());
            assert!(Program::new().compile(&format!("{}x", "a ? b : ".repeat(40))).is_ok());
            assert!(Program::new().compile(&vec!["x"; 100].join(" + ")).is_ok());
        });
    }

    #[test]
    fn numbers_worked_out_while_reading_are_numbers() {
        let mut program = Program::new();
        for code in ["1 + 2 * 3", "-(2 + 3)", "!0", "1 < 2 && 3 > 2", "sin(0) + max(1, 2)", "pow(2, 10) % 7", "$pi * 2", "-5"] {
            let root = program.compile(code).unwrap();
            assert!(matches!(program.nodes[root as usize], Node::Num(_)), "{code}");
        }
        for code in ["1 + x", "rand(1)", "rand(1) + 1", "x[0]", "f = 1", "memset(0, 1, 2)", "fft_permute(0, 64)"] {
            let root = program.compile(code).unwrap();
            assert!(!matches!(program.nodes[root as usize], Node::Num(_)), "{code}");
        }
        assert_eq!(value("1 + 2 * 3 - 4 / 8"), 6.5);
        assert_eq!(value("1 / 0 + 2 % 0"), 0.0);
        assert!(value("log(-1)").is_nan());
    }

    #[test]
    fn numbers_that_do_not_fit_do_not_break_the_operations() {
        // The smallest whole number divided by -1 does not fit a whole number.
        assert_eq!(value("-1e19 % -1"), 0.0);
        assert_eq!(value("x = -1e19; y = -1; x % y"), 0.0);
        assert_eq!(value("1e300 << 99999999999"), i64::MIN as f64);
        assert_eq!(value("x = log(-1); x[3] + x[x] + (x | 1) + (x << 1)"), 1.0);
        // A place that is not a number is no place: it used to be the first.
        assert_eq!(value("0[0] = 5; x = log(-1); x[0]"), 0.0);
        assert_eq!(value("0[0] = 5; x = log(-1); x[0] = 7; 0[0]"), 5.0);
    }

    #[test]
    fn a_place_in_the_array_is_worked_out_once() {
        assert_eq!(value("n = 0; 100[n += 1] += 5; n"), 1.0);
        assert_eq!(value("n = 0; 100[n += 1] = 5; 100[1] + n * 10"), 15.0);
        assert_eq!(value("100[3] = 4; 100[3] *= 5; 100[3]"), 20.0);
        assert_eq!(value("slider2 = 3; n = 1; slider(n += 1) += 4; n * 10 + slider2"), 27.0);
    }

    #[test]
    fn work_in_one_go_is_paid_for() {
        // Nothing but one call, and it would take a good while: stopped, not run.
        for code in ["memset(0, 1, 8000000)", "memcpy(0, 100, 8000000)", "fft(0, 32768)", "convolve_c(0, 100000, 32768)"] {
            let mut program = Program::new();
            let root = program.compile(code).unwrap();
            let mut state = State::new(&program);
            state.run(&program, root, 100);
            assert!(state.stuck, "{code}");
            assert_eq!(state.read(0.0), 0.0, "{code}");
        }
        // A reasonable amount of it is no trouble.
        let (value, _, state) = run("memset(0, 1, 100000); memcpy(200000, 0, 100000); fft(0, 1024); 200000[99999]");
        assert_eq!((value, state.stuck), (1.0, false));
    }

    #[test]
    fn character_constants_need_both_quotes() {
        assert!(Program::new().compile("$'a").is_err());
        assert!(Program::new().compile("$'a + 1").is_err());
        assert!(Program::new().compile("$'").is_err());
        assert_eq!(value("$'a'"), 97.0);
        assert!(Program::new().compile("function f(a, b, c, d, e, f, g, h, i, j, k, l, m, n, o, p, q) ( a ); 0").is_err());
    }

    #[test]
    fn nothing_that_can_be_written_makes_it_panic() {
        let mut dice = Dice(0x9E37_79B9_7F4A_7C15);
        let mut compiled = 0;
        for round in 0..6000 {
            let code = match round % 3 {
                0 | 1 => garbage(&mut dice),
                _ => {
                    let body = expression(&mut dice, 4);
                    format!("function f(a, b) local(c) ( c = a + b; c ); x = 0; y = 1; {body}")
                }
            };
            let mut program = Program::new();
            if let Ok(root) = program.compile(&code) {
                compiled += 1;
                let mut state = State::new(&program);
                state.run(&program, root, 3000);
                // Running again on what the first run left behind.
                state.run(&program, root, 3000);
            }
        }
        // Not a test that only ever fails to read its input.
        assert!(compiled > 1000, "{compiled}");
    }

    #[test]
    fn using_the_last_turn_is_not_being_stuck() {
        let mut program = Program::new();
        let root = program.compile("n = 0; loop(5, n += 1); n").unwrap();
        let mut state = State::new(&program);
        assert_eq!(state.run(&program, root, 5), 5.0);
        assert!(!state.stuck);
        let mut state = State::new(&program);
        state.run(&program, root, 4);
        assert!(state.stuck);
    }
}
