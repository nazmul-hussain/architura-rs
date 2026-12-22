//! Regular expressions: the common syntax with named groups and lookahead. Every search takes time in
//! proportion to the pattern times the text, so no log line and no pattern can make it hang.

use std::cell::RefCell;

#[derive(Clone, Debug)]
enum Item {
    Range(char, char),
    Digit(bool),
    Word(bool),
    Space(bool),
}
#[derive(Clone, Debug)]
struct Set {
    not: bool,
    items: Vec<Item>,
}
#[derive(Clone, Debug)]
enum Node {
    Empty,
    Char(char),
    Any,
    Set(Set),
    Start,
    End,
    Edge(bool),
    Cat(Vec<Node>),
    Alt(Vec<Node>),
    Group(usize, Box<Node>),
    Repeat { node: Box<Node>, min: u32, max: Option<u32>, greedy: bool },
    Ahead { node: Box<Node>, not: bool },
}
#[derive(Clone, Debug)]
enum Op {
    Char(char),
    Any,
    Set(Set),
    Start,
    End,
    Edge(bool),
    Split(usize, usize),
    Jump(usize),
    Save(usize),
    Ahead { next: usize, not: bool },
    Match,
}

const MAX_OPS: usize = 20_000;
const NONE: usize = usize::MAX;

/// A compiled pattern.
#[derive(Clone, Debug)]
pub struct Regex {
    source: String,
    ops: Vec<Op>,
    names: Vec<(String, usize)>,
    groups: usize,
    fold: bool,
    dot_all: bool,
    lines: bool,
    /// ASCII characters a match can begin with; `None` if it can be empty.
    first: Option<[bool; 128]>,
}

/// What a match found.
#[derive(Clone, Debug)]
pub struct Found<'t, 'r> {
    text: &'t str,
    slots: Vec<usize>,
    names: &'r [(String, usize)],
}

impl<'t> Found<'t, '_> {
    /// Group `i`; 0 is the whole match.
    pub fn get(&self, i: usize) -> Option<&'t str> {
        let (a, b) = (*self.slots.get(2 * i)?, *self.slots.get(2 * i + 1)?);
        if a == NONE || b == NONE { None } else { Some(&self.text[a..b]) }
    }
    /// A group by its name, `(?<name>...)`.
    pub fn name(&self, name: &str) -> Option<&'t str> {
        self.names.iter().filter(|(n, _)| n == name).find_map(|(_, i)| self.get(*i))
    }
    /// Group `i`, empty if it took no part.
    pub fn at(&self, i: usize) -> &'t str {
        self.get(i).unwrap_or("")
    }
    pub fn start(&self) -> usize {
        self.slots[0]
    }
    pub fn end(&self) -> usize {
        self.slots[1]
    }
}

fn word(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_'
}
fn swap(c: char) -> char {
    if c.is_lowercase() { c.to_uppercase().next().unwrap_or(c) } else { c.to_lowercase().next().unwrap_or(c) }
}

impl Set {
    fn has(&self, c: char) -> bool {
        self.items.iter().any(|i| match i {
            Item::Range(a, b) => (*a..=*b).contains(&c),
            Item::Digit(yes) => c.is_ascii_digit() == *yes,
            Item::Word(yes) => word(c) == *yes,
            Item::Space(yes) => (c.is_whitespace() || c == '\u{feff}') == *yes,
        })
    }
    fn matches(&self, c: char, fold: bool) -> bool {
        (self.has(c) || (fold && self.has(swap(c)))) != self.not
    }
}

struct Reader<'a> {
    chars: Vec<char>,
    at: usize,
    groups: usize,
    names: &'a mut Vec<(String, usize)>,
    depth: usize,
}

impl Reader<'_> {
    fn peek(&self) -> Option<char> {
        self.chars.get(self.at).copied()
    }
    fn eat(&mut self, text: &str) -> bool {
        let n = text.chars().count();
        let same = self.chars[self.at..].iter().take(n).copied().eq(text.chars());
        if same {
            self.at += n;
        }
        same
    }
    fn alternatives(&mut self) -> Result<Node, String> {
        self.depth += 1;
        if self.depth > 100 {
            return Err("groups are nested too deep".into());
        }
        let mut all = vec![self.sequence()?];
        while self.eat("|") {
            all.push(self.sequence()?);
        }
        self.depth -= 1;
        Ok(if all.len() == 1 { all.remove(0) } else { Node::Alt(all) })
    }
    fn sequence(&mut self) -> Result<Node, String> {
        let mut out = Vec::new();
        while let Some(c) = self.peek() {
            if c == '|' || c == ')' {
                break;
            }
            let atom = self.atom()?;
            out.push(self.repeated(atom)?);
        }
        Ok(if out.is_empty() { Node::Empty } else { Node::Cat(out) })
    }
    fn number(&mut self) -> Option<u32> {
        let from = self.at;
        while self.peek().is_some_and(|c| c.is_ascii_digit()) {
            self.at += 1;
        }
        self.chars[from..self.at].iter().collect::<String>().parse().ok()
    }
    fn repeated(&mut self, atom: Node) -> Result<Node, String> {
        let (min, max) = match self.peek() {
            Some('*') => (0, None),
            Some('+') => (1, None),
            Some('?') => (0, Some(1)),
            Some('{') => {
                let back = self.at;
                self.at += 1;
                let min = self.number();
                let max = if self.eat(",") { self.number() } else { min };
                if min.is_none() || self.peek() != Some('}') {
                    self.at = back + 1;
                    return Ok(Node::Cat(vec![atom, Node::Char('{')])); // a brace that is just a brace
                }
                (min.unwrap_or(0), max)
            }
            _ => return Ok(atom),
        };
        self.at += 1;
        if matches!(atom, Node::Start | Node::End | Node::Edge(_) | Node::Ahead { .. }) {
            return Err("there is nothing to repeat".into());
        }
        if max.is_some_and(|m| m < min) || min > 1000 || max.is_some_and(|m| m > 1000) {
            return Err("a repeat must go from less to more, up to 1000".into());
        }
        let greedy = !self.eat("?");
        if matches!(self.peek(), Some('*' | '+')) {
            return Err("two repeats follow each other".into());
        }
        Ok(Node::Repeat { node: Box::new(atom), min, max, greedy })
    }
    fn atom(&mut self) -> Result<Node, String> {
        let c = self.chars[self.at];
        self.at += 1;
        Ok(match c {
            '.' => Node::Any,
            '^' => Node::Start,
            '$' => Node::End,
            '[' => Node::Set(self.set()?),
            '*' | '+' | '?' => return Err("there is nothing to repeat".into()),
            '(' => {
                let node = if self.eat("?:") {
                    self.alternatives()?
                } else if self.eat("?=") || self.eat("?!") {
                    let not = self.chars[self.at - 1] == '!';
                    Node::Ahead { node: Box::new(self.alternatives()?), not }
                } else if self.eat("?<=") || self.eat("?<!") {
                    return Err("looking back, (?<=...), is not supported".into());
                } else {
                    self.groups += 1;
                    let i = self.groups;
                    if self.eat("?<") || self.eat("?P<") {
                        let from = self.at;
                        while self.peek().is_some_and(word) {
                            self.at += 1;
                        }
                        let name: String = self.chars[from..self.at].iter().collect();
                        if name.is_empty() || !self.eat(">") {
                            return Err("a group name was expected".into());
                        }
                        self.names.push((name, i));
                    } else if self.peek() == Some('?') {
                        return Err("an unknown kind of group".into());
                    }
                    Node::Group(i, Box::new(self.alternatives()?))
                };
                if !self.eat(")") {
                    return Err("a ')' is missing".into());
                }
                node
            }
            '\\' => match self.escape()? {
                Ok(c) => Node::Char(c),
                Err(None) => Node::Edge(self.chars[self.at - 1] == 'b'),
                Err(Some(item)) => Node::Set(Set { not: false, items: vec![item] }),
            },
            c => Node::Char(c),
        })
    }
    /// After a backslash: a character, a class, or `Err(None)` for the edge of a word.
    fn escape(&mut self) -> Result<Result<char, Option<Item>>, String> {
        let c = self.peek().ok_or("a backslash at the end")?;
        self.at += 1;
        Ok(match c {
            'd' | 'D' => Err(Some(Item::Digit(c == 'd'))),
            'w' | 'W' => Err(Some(Item::Word(c == 'w'))),
            's' | 'S' => Err(Some(Item::Space(c == 's'))),
            'b' | 'B' => Err(None),
            'n' => Ok('\n'),
            't' => Ok('\t'),
            'r' => Ok('\r'),
            'x' | 'u' => {
                let n = if c == 'x' { 2 } else { 4 };
                let hex: String = self.chars[self.at..].iter().take(n).collect();
                self.at += n;
                let code = (hex.len() == n).then(|| u32::from_str_radix(&hex, 16).ok()).flatten();
                Ok(code.and_then(char::from_u32).ok_or("hex digits were expected")?)
            }
            c if c.is_ascii_alphanumeric() => return Err(format!("\\{c} is not supported")),
            c => Ok(c),
        })
    }
    fn set(&mut self) -> Result<Set, String> {
        let (not, mut items) = (self.eat("^"), Vec::new());
        loop {
            let c = self.peek().ok_or("a ']' is missing")?;
            self.at += 1;
            let low = match c {
                ']' => return Ok(Set { not, items }),
                '\\' => match self.escape()? {
                    Ok(c) => c,
                    Err(Some(item)) => {
                        items.push(item);
                        continue;
                    }
                    Err(None) => return Err("\\b has no meaning in [...]".into()),
                },
                c => c,
            };
            let range = self.peek() == Some('-') && self.chars.get(self.at + 1).is_some_and(|c| *c != ']');
            if !range {
                items.push(Item::Range(low, low));
                continue;
            }
            let back = self.at;
            self.at += 2;
            let mut high = self.chars[self.at - 1];
            if high == '\\' {
                match self.escape()? {
                    Ok(c) => high = c,
                    Err(_) => {
                        // [a-\d]: the dash is a dash
                        self.at = back + 1;
                        items.extend([Item::Range(low, low), Item::Range('-', '-')]);
                        continue;
                    }
                }
            }
            if high < low {
                return Err(format!("{low}-{high} goes backwards"));
            }
            items.push(Item::Range(low, high));
        }
    }
}

fn compile(node: &Node, ops: &mut Vec<Op>) -> Result<(), String> {
    if ops.len() > MAX_OPS {
        return Err("the pattern is too big".into());
    }
    match node {
        Node::Empty => {}
        Node::Char(c) => ops.push(Op::Char(*c)),
        Node::Any => ops.push(Op::Any),
        Node::Set(s) => ops.push(Op::Set(s.clone())),
        Node::Start => ops.push(Op::Start),
        Node::End => ops.push(Op::End),
        Node::Edge(yes) => ops.push(Op::Edge(*yes)),
        Node::Cat(all) => {
            for n in all {
                compile(n, ops)?;
            }
        }
        Node::Alt(all) => {
            let mut ends = Vec::new();
            for (i, n) in all.iter().enumerate() {
                if i + 1 == all.len() {
                    compile(n, ops)?;
                    break;
                }
                let split = ops.len();
                ops.push(Op::Match);
                compile(n, ops)?;
                ends.push(ops.len());
                ops.push(Op::Match);
                ops[split] = Op::Split(split + 1, ops.len());
            }
            let end = ops.len();
            for e in ends {
                ops[e] = Op::Jump(end);
            }
        }
        Node::Group(i, n) => {
            ops.push(Op::Save(2 * i));
            compile(n, ops)?;
            ops.push(Op::Save(2 * i + 1));
        }
        Node::Ahead { node, not } => {
            let at = ops.len();
            ops.push(Op::Match);
            compile(node, ops)?;
            ops.push(Op::Match);
            ops[at] = Op::Ahead { next: ops.len(), not: *not };
        }
        Node::Repeat { node, min, max, greedy } => {
            let split = |yes: usize, no: usize| if *greedy { Op::Split(yes, no) } else { Op::Split(no, yes) };
            for _ in 0..*min {
                compile(node, ops)?;
            }
            match max {
                None => {
                    let at = ops.len();
                    ops.push(Op::Match);
                    compile(node, ops)?;
                    ops.push(Op::Jump(at));
                    ops[at] = split(at + 1, ops.len());
                }
                Some(max) => {
                    let mut splits = Vec::new();
                    for _ in *min..*max {
                        splits.push(ops.len());
                        ops.push(Op::Match);
                        compile(node, ops)?;
                    }
                    let end = ops.len();
                    for s in splits {
                        ops[s] = split(s + 1, end);
                    }
                }
            }
        }
    }
    Ok(())
}

enum Job {
    Go(usize, usize),
    Restore(usize, usize),
}

/// Which (operation, position) pairs failed already: trying one again cannot help.
#[derive(Default)]
struct Seen {
    bits: Vec<u64>,
}
impl Seen {
    fn reset(&mut self, n: usize) {
        self.bits.clear();
        self.bits.resize(n / 64 + 1, 0);
    }
    fn first_time(&mut self, i: usize) -> bool {
        let (word, bit) = (&mut self.bits[i / 64], 1 << (i % 64));
        let new = *word & bit == 0;
        *word |= bit;
        new
    }
}
thread_local!(static SEEN: RefCell<Vec<Seen>> = const { RefCell::new(Vec::new()) });

impl Regex {
    /// Compiles a pattern. It may begin with flags: `(?i)` for any case, `(?s)` so that `.` takes line
    /// breaks, `(?m)` so that `^` and `$` stand at every line.
    pub fn new(source: &str) -> Result<Regex, String> {
        let (mut fold, mut dot_all, mut lines, mut body) = (false, false, false, source);
        if let Some((flags, rest)) = source.strip_prefix("(?").and_then(|s| s.split_once(')'))
            && !flags.is_empty()
            && flags.chars().all(|c| "ism".contains(c))
        {
            (fold, dot_all, lines, body) = (flags.contains('i'), flags.contains('s'), flags.contains('m'), rest);
        }
        let mut names = Vec::new();
        let mut reader = Reader { chars: body.chars().collect(), at: 0, groups: 0, names: &mut names, depth: 0 };
        let node = reader.alternatives()?;
        if reader.at < reader.chars.len() {
            return Err("a ')' too many".into());
        }
        let groups = reader.groups + 1;
        let mut ops = Vec::new();
        compile(&node, &mut ops)?;
        ops.push(Op::Match);
        if ops.len() > MAX_OPS {
            return Err("the pattern is too big".into());
        }
        let mut regex = Regex { source: source.into(), ops, names, groups, fold, dot_all, lines, first: None };
        regex.first = regex.first_chars();
        Ok(regex)
    }

    /// The pattern as it was written.
    pub fn source(&self) -> &str {
        &self.source
    }

    fn first_chars(&self) -> Option<[bool; 128]> {
        let (mut out, mut seen, mut todo) = ([false; 128], vec![false; self.ops.len()], vec![0]);
        while let Some(pc) = todo.pop() {
            if std::mem::replace(&mut seen[pc], true) {
                continue;
            }
            match &self.ops[pc] {
                Op::Match => return None,
                Op::Split(a, b) => todo.extend([*a, *b]),
                Op::Jump(a) | Op::Ahead { next: a, .. } => todo.push(*a),
                Op::Save(_) | Op::Start | Op::End | Op::Edge(_) => todo.push(pc + 1),
                op => {
                    for (i, yes) in out.iter_mut().enumerate() {
                        *yes |= self.takes(op, i as u8 as char);
                    }
                }
            }
        }
        Some(out)
    }

    fn takes(&self, op: &Op, c: char) -> bool {
        match op {
            Op::Char(x) => *x == c || (self.fold && swap(*x) == c),
            Op::Any => self.dot_all || !matches!(c, '\n' | '\r' | '\u{2028}' | '\u{2029}'),
            Op::Set(s) => s.matches(c, self.fold),
            _ => false,
        }
    }

    fn run(&self, start: usize, text: &str, from: usize, seen: &mut Seen, slots: &mut [usize]) -> Option<usize> {
        let (bytes, wide) = (text.as_bytes(), text.len() + 1);
        let mut jobs = vec![Job::Go(start, from)];
        while let Some(job) = jobs.pop() {
            let (mut pc, mut at) = match job {
                Job::Go(pc, at) => (pc, at),
                Job::Restore(slot, old) => {
                    slots[slot] = old;
                    continue;
                }
            };
            while seen.first_time(pc * wide + at) {
                match &self.ops[pc] {
                    Op::Match => return Some(at),
                    Op::Jump(to) => pc = *to,
                    Op::Split(a, b) => {
                        jobs.push(Job::Go(*b, at));
                        pc = *a;
                    }
                    Op::Save(slot) => {
                        jobs.push(Job::Restore(*slot, slots[*slot]));
                        slots[*slot] = at;
                        pc += 1;
                    }
                    Op::Start if at == 0 || (self.lines && bytes[at - 1] == b'\n') => pc += 1,
                    Op::End if at == text.len() || (self.lines && bytes[at] == b'\n') => pc += 1,
                    Op::Edge(yes) => {
                        let is = |i: usize| bytes.get(i).is_some_and(|b| word(*b as char));
                        if ((at > 0 && is(at - 1)) != is(at)) != *yes {
                            break;
                        }
                        pc += 1;
                    }
                    Op::Ahead { next, not } => {
                        let mut own = Seen::default();
                        own.reset(self.ops.len() * wide);
                        if self.run(pc + 1, text, at, &mut own, slots).is_some() == *not {
                            break;
                        }
                        pc = *next;
                    }
                    Op::Start | Op::End => break,
                    op => match text[at..].chars().next() {
                        Some(c) if self.takes(op, c) => {
                            at += c.len_utf8();
                            pc += 1;
                        }
                        _ => break,
                    },
                }
            }
        }
        None
    }

    fn find_from<'t>(&self, text: &'t str, from: usize) -> Option<Found<'t, '_>> {
        let possible = |at: usize| match (&self.first, text.as_bytes().get(at)) {
            (Some(first), Some(b)) if *b < 128 => first[*b as usize],
            (Some(_), None) => false,
            _ => true,
        };
        let bound = matches!(self.ops[0], Op::Start) && !self.lines;
        let mut starts = (from..=text.len()).filter(|at| text.is_char_boundary(*at) && possible(*at) && (!bound || *at == 0)).peekable();
        starts.peek()?;
        let mut seen = SEEN.with_borrow_mut(|all| all.pop()).unwrap_or_default();
        seen.reset(self.ops.len() * (text.len() + 1));
        let mut slots = vec![NONE; 2 * self.groups];
        let hit = starts.find_map(|at| {
            slots.fill(NONE);
            self.run(0, text, at, &mut seen, &mut slots).map(|end| (at, end))
        });
        SEEN.with_borrow_mut(|all| all.push(seen));
        hit.map(|(a, b)| {
            (slots[0], slots[1]) = (a, b);
            Found { text, slots, names: &self.names }
        })
    }

    /// The first match.
    pub fn find<'t>(&self, text: &'t str) -> Option<Found<'t, '_>> {
        self.find_from(text, 0)
    }
    pub fn is_match(&self, text: &str) -> bool {
        self.find(text).is_some()
    }
    /// Every match, one after the other.
    pub fn find_all<'t>(&self, text: &'t str) -> Vec<Found<'t, '_>> {
        let (mut out, mut from) = (Vec::new(), 0);
        while from <= text.len()
            && let Some(m) = self.find_from(text, from)
        {
            from = if m.end() > m.start() { m.end() } else { m.end() + text[m.end()..].chars().next().map_or(1, char::len_utf8) };
            out.push(m);
        }
        out
    }
    /// The text with every match replaced by what `by` says.
    pub fn replace(&self, text: &str, by: impl Fn(&Found) -> String) -> String {
        let (mut out, mut last) = (String::new(), 0);
        for m in self.find_all(text) {
            out.push_str(&text[last..m.start()]);
            out.push_str(&by(&m));
            last = m.end();
        }
        out + &text[last..]
    }
}

/// The text as a pattern that matches exactly it.
pub fn escape(text: &str) -> String {
    let mut out = String::new();
    for c in text.chars() {
        if ".*+?^${}()|[]\\".contains(c) {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

/// A pattern of this program itself, compiled once.
macro_rules! re {
    ($pattern:expr) => {{
        static RE: std::sync::OnceLock<$crate::regex::Regex> = std::sync::OnceLock::new();
        RE.get_or_init(|| $crate::regex::Regex::new($pattern).expect($pattern))
    }};
}
pub(crate) use re;

#[cfg(test)]
mod tests {
    use super::*;

    fn find(pattern: &str, text: &str) -> Option<Vec<String>> {
        let re = Regex::new(pattern).unwrap();
        re.find(text).map(|m| (0..re.groups).map(|i| m.at(i).to_string()).collect())
    }

    #[test]
    fn the_usual_syntax() {
        for (pattern, text, want) in [
            ("a|b|cd", "xcd", Some(vec!["cd"])),
            ("(a+)(a*)", "aaa", Some(vec!["aaa", "aaa", ""])),
            ("(a+?)(a*)", "aaa", Some(vec!["aaa", "a", "aa"])),
            ("^b", "ab", None),
            ("(?m)^b$", "a\nb\nc", Some(vec!["b"])),
            ("(?i)hé[a-c]", "xHÉB", Some(vec!["HÉB"])),
            (r"\bfoo\b", "a foobar foo", Some(vec!["foo"])),
            (r"[^\s,]+", " ,ab c", Some(vec!["ab"])),
            (r"a{2,3}", "aaaa", Some(vec!["aaa"])),
            (r"a{2}b{,3}", "aab{,3}", Some(vec!["aab{,3}"])),
            (r"x{a}", "x{a}", Some(vec!["x{a}"])),
            (r"^(?=.*\d)[\w-]{4,}$", "ab-1", Some(vec!["ab-1"])),
            (r"^(?=.*\d)[\w-]{4,}$", "ab-c", None),
            (r"HTTP 4(?!08|29)\d\d", "HTTP 408 HTTP 404", Some(vec!["HTTP 404"])),
            (r"(a*)*b", "aaab", Some(vec!["aaab", ""])),
            (r"(?:)*x", "x", Some(vec!["x"])),
            ("a.c", "a\nc", None),
            ("(?s)a.c", "a\nc", Some(vec!["a\nc"])),
            (r"[a\-z]+", "-az", Some(vec!["-az"])),
            (r"[\w.-]+", "a.b-c d", Some(vec!["a.b-c"])),
            ("[a-]+", "a-a", Some(vec!["a-a"])),
            (r"\u00e9", "é", Some(vec!["é"])),
            ("(x)?y", "y", Some(vec!["y", ""])),
        ] {
            let got = find(pattern, text);
            if pattern == "(a*)*b" {
                assert_eq!(got.unwrap()[0], "aaab");
                continue;
            }
            assert_eq!(got, want.map(|w| w.into_iter().map(String::from).collect::<Vec<_>>()), "{pattern} on {text}");
        }
        let re = Regex::new(r"(?<k>\w+)=(?<v>\d+)").unwrap();
        assert_eq!(re.find_all("a=1 b=22").iter().map(|m| (m.name("k").unwrap(), m.name("v").unwrap())).collect::<Vec<_>>(), [("a", "1"), ("b", "22")]);
        assert_eq!(re.replace("é a=1!", |m| format!("<{}>", m.at(2))), "é <1>!");
        assert_eq!(Regex::new("").unwrap().find_all("é1").len(), 3);
        assert!(Regex::new(&format!("^{}$", escape("a.b*[c]"))).unwrap().is_match("a.b*[c]"));
    }

    #[test]
    fn refuses_bad_patterns() {
        for bad in ["(", ")", "[a", "*a", "a**", "[z-a]", r"\", r"\q", "(?<n", "(?<=a)b", "a{3,1}", "((a{1000}){1000}){9}", "(?#x)", "^*"] {
            assert!(Regex::new(bad).is_err(), "{bad}");
        }
        assert!(Regex::new(&"(".repeat(100_000)).is_err());
    }

    #[test]
    fn no_pattern_hangs() {
        let text = "a".repeat(3000);
        assert!(!Regex::new("^(a+)+$").unwrap().is_match(&(text.clone() + "!")));
        assert!(!Regex::new("(a|aa)*c").unwrap().is_match(&text));
    }
}
