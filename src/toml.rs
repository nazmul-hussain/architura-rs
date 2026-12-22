//! Reads the config file: the parts of TOML that a config needs. Dates are not read.

use crate::json::Json;

struct Reader<'a> {
    text: &'a str,
    at: usize,
}

/// A TOML document as a value. The error names the line.
pub fn parse(text: &str) -> Result<Json, String> {
    let mut r = Reader { text: text.trim_start_matches('\u{feff}'), at: 0 };
    let mut root = Json::Obj(vec![]);
    let mut here: Vec<String> = vec![];
    let mut made: Vec<Vec<String>> = vec![];
    r.document(&mut root, &mut here, &mut made).map_err(|e| format!("line {}: {e}", 1 + r.text[..r.at.min(r.text.len())].matches('\n').count()))?;
    Ok(root)
}

/// The table at `path`; of a list of tables the last one. Tables on the way are made.
fn table<'a>(root: &'a mut Json, path: &[String]) -> Result<&'a mut Vec<(String, Json)>, String> {
    let mut at = root;
    for key in path {
        let Json::Obj(list) = at else { return Err(format!("\"{key}\" is not in a table")) };
        let i = list.iter().position(|(k, _)| k == key).unwrap_or_else(|| {
            list.push((key.clone(), Json::Obj(vec![])));
            list.len() - 1
        });
        at = &mut list[i].1;
        if let Json::Arr(all) = at {
            at = all.last_mut().ok_or("an empty list")?;
        }
    }
    if let Json::Obj(list) = at { Ok(list) } else { Err(format!("\"{}\" is not a table", path.join("."))) }
}

fn put(root: &mut Json, path: &[String], value: Json) -> Result<(), String> {
    let (key, before) = path.split_last().ok_or("a key was expected")?;
    let list = table(root, before)?;
    if list.iter().any(|(k, _)| k == key) {
        return Err(format!("\"{key}\" is there twice"));
    }
    list.push((key.clone(), value));
    Ok(())
}

impl Reader<'_> {
    fn rest(&self) -> &str {
        &self.text[self.at..]
    }
    fn peek(&self) -> Option<char> {
        self.rest().chars().next()
    }
    fn eat(&mut self, s: &str) -> bool {
        let yes = self.rest().starts_with(s);
        if yes {
            self.at += s.len();
        }
        yes
    }
    fn space(&mut self) {
        while matches!(self.peek(), Some(' ' | '\t')) {
            self.at += 1;
        }
    }
    /// Spaces, line breaks and comments.
    fn blank(&mut self) {
        loop {
            match self.peek() {
                Some(' ' | '\t' | '\r' | '\n') => self.at += 1,
                Some('#') => self.at += self.rest().find('\n').unwrap_or(self.rest().len()),
                _ => return,
            }
        }
    }
    fn end_of_line(&mut self) -> Result<(), String> {
        self.space();
        if matches!(self.peek(), None | Some('\n' | '\r' | '#')) { Ok(()) } else { Err("the line should end here".into()) }
    }

    fn document(&mut self, root: &mut Json, here: &mut Vec<String>, made: &mut Vec<Vec<String>>) -> Result<(), String> {
        loop {
            self.blank();
            if self.peek().is_none() {
                return Ok(());
            }
            if self.eat("[[") {
                *here = self.keys()?;
                if !self.eat("]]") {
                    return Err("']]' was expected".into());
                }
                let (key, before) = here.split_last().ok_or("a name was expected")?;
                let list = table(root, before)?;
                match list.iter_mut().find(|(k, _)| k == key) {
                    Some((_, Json::Arr(all))) => all.push(Json::Obj(vec![])),
                    Some(_) => return Err(format!("\"{key}\" is there already, and is not a list")),
                    None => list.push((key.clone(), Json::Arr(vec![Json::Obj(vec![])]))),
                }
                let name = here.clone();
                made.retain(|m| !m.starts_with(&name));
            } else if self.eat("[") {
                *here = self.keys()?;
                if !self.eat("]") {
                    return Err("']' was expected".into());
                }
                if made.contains(here) {
                    return Err(format!("[{}] is there twice", here.join(".")));
                }
                made.push(here.clone());
                table(root, here)?;
            } else {
                let mut path = here.clone();
                path.extend(self.keys()?);
                if !self.eat("=") {
                    return Err("'=' was expected".into());
                }
                let from = self.at;
                let value = self.value(0)?;
                if let Err(e) = put(root, &path, value) {
                    self.at = from;
                    return Err(e);
                }
            }
            self.end_of_line()?;
        }
    }

    fn keys(&mut self) -> Result<Vec<String>, String> {
        let mut out = Vec::new();
        loop {
            self.space();
            out.push(match self.peek() {
                Some('"' | '\'') => self.string()?,
                _ => {
                    let n = self.rest().bytes().take_while(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-')).count();
                    if n == 0 {
                        return Err("a name was expected".into());
                    }
                    self.at += n;
                    self.text[self.at - n..self.at].to_string()
                }
            });
            self.space();
            if !self.eat(".") {
                return Ok(out);
            }
        }
    }

    fn string(&mut self) -> Result<String, String> {
        for (quote, raw) in [("'''", true), ("\"\"\"", false), ("'", true), ("\"", false)] {
            if !self.eat(quote) {
                continue;
            }
            let long = quote.len() == 3;
            if long && !self.eat("\r\n") {
                self.eat("\n");
            }
            let mut out = String::new();
            loop {
                if self.eat(quote) {
                    // up to two more quotes belong to the text
                    while long && self.eat(&quote[..1]) {
                        out.push_str(&quote[..1]);
                    }
                    return Ok(out);
                }
                let c = self.peek().filter(|c| long || *c != '\n').ok_or("the text does not end")?;
                self.at += c.len_utf8();
                if c != '\\' || raw {
                    out.push(c);
                    continue;
                }
                let e = self.peek().ok_or("the text does not end")?;
                self.at += e.len_utf8();
                match e {
                    'n' => out.push('\n'),
                    't' => out.push('\t'),
                    'r' => out.push('\r'),
                    '"' | '\\' => out.push(e),
                    'u' | 'U' => {
                        let n = if e == 'u' { 4 } else { 8 };
                        let code = self.rest().get(..n).and_then(|h| u32::from_str_radix(h, 16).ok()).and_then(char::from_u32);
                        out.push(code.ok_or("hex digits were expected")?);
                        self.at += n;
                    }
                    '\n' | '\r' | ' ' | '\t' if long => {
                        while matches!(self.peek(), Some(' ' | '\t' | '\n' | '\r')) {
                            self.at += 1;
                        }
                    }
                    _ => return Err(format!("\\{e} is not known. A pattern is easier in single quotes: '\\d+'")),
                }
            }
        }
        Err("a text in quotes was expected".into())
    }

    fn value(&mut self, depth: usize) -> Result<Json, String> {
        if depth > 50 {
            return Err("nested too deep".into());
        }
        self.space();
        match self.peek() {
            Some('"' | '\'') => self.string().map(Json::Str),
            Some('[') => {
                self.at += 1;
                let mut out = Vec::new();
                loop {
                    self.blank();
                    if self.eat("]") {
                        return Ok(Json::Arr(out));
                    }
                    out.push(self.value(depth + 1)?);
                    self.blank();
                    if !self.eat(",") && self.peek() != Some(']') {
                        return Err("',' or ']' was expected".into());
                    }
                }
            }
            Some('{') => {
                self.at += 1;
                let mut out = Json::Obj(vec![]);
                loop {
                    self.blank();
                    if self.eat("}") {
                        return Ok(out);
                    }
                    let path = self.keys()?;
                    if !self.eat("=") {
                        return Err("'=' was expected".into());
                    }
                    let value = self.value(depth + 1)?;
                    put(&mut out, &path, value)?;
                    self.blank();
                    if !self.eat(",") && self.peek() != Some('}') {
                        return Err("',' or '}' was expected".into());
                    }
                }
            }
            _ => {
                let n = self.rest().bytes().take_while(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'+' | b'.')).count();
                let word = &self.text[self.at..self.at + n];
                let value = match word {
                    "true" => Json::Bool(true),
                    "false" => Json::Bool(false),
                    _ => {
                        let clean = word.replace('_', "");
                        let number = clean.starts_with(|c: char| c.is_ascii_digit() || c == '-' || c == '+');
                        Json::Num(clean.parse().ok().filter(|_| number).ok_or("a value was expected; put text in quotes")?)
                    }
                };
                self.at += n;
                Ok(value)
            }
        }
    }
}

/// A text as TOML, in single quotes where that keeps a pattern readable.
pub fn quote(text: &str) -> String {
    if !text.contains(['\'', '\n', '\r', '\t']) && !text.chars().any(char::is_control) { format!("'{text}'") } else { Json::from(text).to_string() }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_a_config() {
        let v = parse(
            "# hello\nname = \"My \\\"shop\\\"\"  # x\nhours = 1_000\n\n[[logs]]\nfile = 'C:\\a.log'\nas = \"a\"\n[[logs]]\ncommand = '''it's'''\n[logs.headers]\nx-a = \"1\"\n\n[limits.api]\ngood = 1.5\n[limits]\ndb = { good = 1, bad = 2 }\n[nodes.\"a b\"]\nat = [\n 1, # one\n -2,\n]\non = true\r\n",
        )
        .unwrap();
        assert_eq!(
            v.to_string(),
            r#"{"name":"My \"shop\"","hours":1000,"logs":[{"file":"C:\\a.log","as":"a"},{"command":"it's","headers":{"x-a":"1"}}],"limits":{"api":{"good":1.5},"db":{"good":1,"bad":2}},"nodes":{"a b":{"at":[1,-2],"on":true}}}"#
        );
    }

    #[test]
    fn says_what_is_wrong_and_where() {
        for (text, line) in
            [("a = 1\nb = x", 2), ("a = 1\na = 2", 2), ("a", 1), ("[a\nb=1", 1), ("a = \"x", 1), ("\n\na = [1 2]", 3), ("a = '\\d' x", 1), ("[a]\n[a]", 2), ("a = \"\\d\"", 1), ("a=1\n[a]", 2)]
        {
            let e = parse(text).unwrap_err();
            assert!(e.starts_with(&format!("line {line}:")), "{text}: {e}");
        }
    }

    #[test]
    fn quotes_come_back() {
        for text in [r"^\s*PAY\s+(?<ms>\d+)$", "it's \\d", "a\nb"] {
            assert_eq!(parse(&format!("a = {}", quote(text))).unwrap().get("a").unwrap().str(), Some(text));
        }
    }
}
