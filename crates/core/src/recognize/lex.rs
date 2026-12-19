//! Quote-aware scanner for shell command lines (design §10.3).
//!
//! `shell-words` removes quoting but does not know shell operators: `a&&b`,
//! `x;` and `2>&1` come back as ordinary words, and a quoted `"a && b"`
//! looks the same as an unquoted one once split. This scanner finds words,
//! operators and redirections with the quoting still in place, and hands
//! each word to `shell-words` to unquote. Whatever it does not model makes
//! the word unresolvable, the command opaque, or the whole line `None`;
//! each of those registers nothing.

/// An operator between two commands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Op {
    /// `&&`.
    And,
    /// `||`.
    Or,
    /// `|` or `|&`.
    Pipe,
    /// `;` or a newline.
    Seq,
    /// `&`.
    Background,
}

/// One shell word.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Word {
    /// The word with its quoting removed (by `shell-words`).
    pub(crate) text: String,
    /// The shell would expand it (parameter, command, arithmetic, glob,
    /// brace, process substitution, `~user`), so its value is not known
    /// statically.
    pub(crate) unresolvable: bool,
    /// It starts with an unquoted `~` followed by `/` or nothing.
    pub(crate) tilde: bool,
    /// It is a `NAME=value` word with an unquoted name: the name.
    pub(crate) assigns: Option<String>,
    /// Some part of it was quoted or escaped, so it is never a shell
    /// keyword.
    pub(crate) quoted: bool,
}

/// One simple command, without its redirections.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(crate) struct SimpleCommand {
    /// Its words, in order.
    pub(crate) words: Vec<Word>,
    /// It holds a construct the scanner does not model (a subshell).
    pub(crate) opaque: bool,
    /// The text inside each of its subshells' parentheses, unscanned.
    pub(crate) subshells: Vec<String>,
    /// One of its redirections sends standard output elsewhere (`>`,
    /// `>>`, `>|`, `&>`, `>&`, or any of them on fd 1).
    pub(crate) stdout_redirected: bool,
    /// Target words of file-writing redirections (`>`, `>>`, `>|`, `&>`, `&>>`).
    pub(crate) write_redirects: Vec<Word>,
}

/// A whole command line: each simple command with the operator after it.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(crate) struct Script {
    /// Commands in order; the last one's operator is `None`, `Seq` or
    /// `Background`.
    pub(crate) commands: Vec<(SimpleCommand, Option<Op>)>,
}

/// Scan `input`; `None` when it is not well-formed shell this scanner can
/// follow (an unterminated quote, an unbalanced parenthesis, a dangling
/// operator, `;;`, an unterminated heredoc).
pub(crate) fn scan(input: &str) -> Option<Script> {
    Scanner {
        s: input.chars().collect(),
        i: 0,
        script: Script::default(),
        cmd: SimpleCommand::default(),
        word: RawWord::default(),
        redirect_target: false,
        write_redirect_target: false,
        heredocs: Vec::new(),
    }
    .run()
}

#[derive(Default)]
struct RawWord {
    raw: String,
    started: bool,
    quoted: bool,
    unresolvable: bool,
    tilde: bool,
}

struct Scanner {
    s: Vec<char>,
    i: usize,
    script: Script,
    cmd: SimpleCommand,
    word: RawWord,
    /// The next word is a redirection's target, not an argument.
    redirect_target: bool,
    /// Whether the current redirection target is a file-write (`>`, `>>`, `>|`, `&>`).
    write_redirect_target: bool,
    /// Heredocs waiting for the end of the line.
    heredocs: Vec<Heredoc>,
}

/// A heredoc waiting for its body.
struct Heredoc {
    delim: String,
    /// `<<-`: leading tabs are stripped.
    strip: bool,
    /// The delimiter was quoted, so the body is literal: a trailing `\`
    /// does not join lines.
    quoted: bool,
}

fn is_name(s: &str) -> bool {
    let mut c = s.chars();
    c.next()
        .is_some_and(|f| f.is_ascii_alphabetic() || f == '_')
        && c.all(|x| x.is_ascii_alphanumeric() || x == '_')
}

impl Scanner {
    fn peek(&self, k: usize) -> Option<char> {
        self.s.get(self.i + k).copied()
    }

    fn push(&mut self, c: char) {
        self.word.raw.push(c);
        self.word.started = true;
    }

    /// Copy `s[from..to]` into the current word.
    fn push_span(&mut self, from: usize, to: usize) {
        let span: String = self.s[from..to].iter().collect();
        self.word.raw.push_str(&span);
        self.word.started = true;
    }

    fn end_word(&mut self) -> Option<()> {
        if !self.word.started {
            return Some(());
        }
        let w = std::mem::take(&mut self.word);
        let is_write_redir = std::mem::take(&mut self.write_redirect_target);
        if std::mem::take(&mut self.redirect_target) {
            if is_write_redir
                && let Ok(mut v) = shell_words::split(&w.raw)
                && v.len() == 1
                && let Some(text) = v.pop()
            {
                self.cmd.write_redirects.push(Word {
                    text,
                    unresolvable: w.unresolvable,
                    tilde: w.tilde,
                    assigns: None,
                    quoted: w.quoted,
                });
            }
            return Some(());
        }
        let text = match shell_words::split(&w.raw) {
            Ok(mut v) if v.len() == 1 => v.pop().unwrap_or_default(),
            _ if w.unresolvable => w.raw.clone(),
            _ => return None,
        };
        let assigns = w
            .raw
            .split_once('=')
            .map(|(n, _)| n)
            .filter(|n| is_name(n))
            .map(str::to_owned);
        self.cmd.words.push(Word {
            text,
            unresolvable: w.unresolvable,
            tilde: w.tilde,
            assigns,
            quoted: w.quoted,
        });
        Some(())
    }

    fn end_command(&mut self, op: Option<Op>) -> Option<()> {
        self.end_word()?;
        if self.redirect_target {
            return None;
        }
        let cmd = std::mem::take(&mut self.cmd);
        let empty = cmd.words.is_empty() && !cmd.opaque;
        match (empty, op) {
            // Blank lines and a trailing `;` or `&` are fine.
            (true, Some(Op::Seq) | None) => Some(()),
            (true, Some(Op::Background)) if self.script.commands.is_empty() => None,
            // `&& a`, `a | | b`.
            (true, _) => None,
            (false, op) => {
                self.script.commands.push((cmd, op));
                Some(())
            }
        }
    }

    fn run(mut self) -> Option<Script> {
        while let Some(c) = self.peek(0) {
            match c {
                ' ' | '\t' => {
                    self.end_word()?;
                    self.i += 1;
                }
                '\n' => {
                    self.i += 1;
                    self.newline()?;
                }
                '#' if !self.word.started => {
                    while self.peek(0).is_some_and(|c| c != '\n') {
                        self.i += 1;
                    }
                }
                '\\' => match self.peek(1) {
                    Some('\n') => self.i += 2,
                    Some(n) => {
                        self.push('\\');
                        self.push(n);
                        self.word.quoted = true;
                        self.i += 2;
                    }
                    None => return None,
                },
                '\'' => {
                    let end = self.single_quote_end(self.i)?;
                    self.push_span(self.i, end);
                    self.word.quoted = true;
                    self.i = end;
                }
                '"' => {
                    let start = self.i;
                    let (end, expands) = self.double_quote_end(self.i)?;
                    self.push_span(start, end);
                    self.word.quoted = true;
                    self.word.unresolvable |= expands;
                    self.i = end;
                }
                '$' => {
                    let end = self.dollar_end(self.i)?;
                    self.push_span(self.i, end);
                    self.word.unresolvable = true;
                    self.i = end;
                }
                '`' => {
                    let end = self.backtick_end(self.i)?;
                    self.push_span(self.i, end);
                    self.word.unresolvable = true;
                    self.i = end;
                }
                '(' => {
                    let end = self.paren_end(self.i)?;
                    if self.word.started {
                        // A zsh glob qualifier or similar.
                        self.push_span(self.i, end);
                        self.word.unresolvable = true;
                    } else {
                        self.cmd.opaque = true;
                        self.cmd
                            .subshells
                            .push(self.s[self.i + 1..end - 1].iter().collect());
                    }
                    self.i = end;
                }
                ')' => return None,
                '*' | '?' | '[' | '{' | '}' => {
                    self.push(c);
                    self.word.unresolvable = true;
                    self.i += 1;
                }
                '~' if !self.word.started => {
                    self.push('~');
                    self.i += 1;
                    match self.peek(0) {
                        None | Some('/' | ' ' | '\t' | '\n' | ';' | '&' | '|' | '<' | '>') => {
                            self.word.tilde = true;
                        }
                        Some(_) => self.word.unresolvable = true,
                    }
                }
                ';' => {
                    if self.peek(1) == Some(';') || self.peek(1) == Some('&') {
                        return None;
                    }
                    self.i += 1;
                    self.end_word()?;
                    if self.cmd.words.is_empty() && !self.cmd.opaque {
                        // `; ;` or a leading `;`.
                        return None;
                    }
                    self.end_command(Some(Op::Seq))?;
                }
                '&' => match self.peek(1) {
                    Some('&') => {
                        self.i += 2;
                        self.end_command(Some(Op::And))?;
                    }
                    Some('>') => {
                        self.end_word()?;
                        self.cmd.stdout_redirected = true;
                        self.i += 2;
                        if self.peek(0) == Some('>') {
                            self.i += 1;
                        }
                        self.write_redirect_target = true;
                        self.begin_redirect()?;
                    }
                    _ => {
                        self.i += 1;
                        self.end_command(Some(Op::Background))?;
                    }
                },
                '|' => {
                    let op = if self.peek(1) == Some('|') {
                        Op::Or
                    } else {
                        Op::Pipe
                    };
                    self.i += if matches!(self.peek(1), Some('|' | '&')) {
                        2
                    } else {
                        1
                    };
                    self.end_command(Some(op))?;
                }
                '<' | '>' => self.redirect(c)?,
                _ => {
                    self.push(c);
                    self.i += 1;
                }
            }
        }
        if !self.heredocs.is_empty() {
            return None;
        }
        self.end_command(None)?;
        if let Some((_, Some(Op::And | Op::Or | Op::Pipe))) = self.script.commands.last() {
            return None;
        }
        Some(self.script)
    }

    /// A newline: ends the command unless the line ends in `&&`, `||` or
    /// `|`, then skips any heredoc bodies that start here.
    fn newline(&mut self) -> Option<()> {
        self.end_word()?;
        let continues = self.cmd.words.is_empty()
            && !self.cmd.opaque
            && matches!(
                self.script.commands.last(),
                Some((_, Some(Op::And | Op::Or | Op::Pipe)))
            );
        if !continues {
            self.end_command(Some(Op::Seq))?;
        }
        let pending = std::mem::take(&mut self.heredocs);
        for h in pending {
            self.i = self.skip_heredoc_body(self.i, &h)?;
        }
        Some(())
    }

    /// Skip the lines of a heredoc body starting at `i`, through the line
    /// that is `delim`; the index after it.
    fn skip_heredoc_body(&self, mut i: usize, h: &Heredoc) -> Option<usize> {
        loop {
            if i >= self.s.len() {
                return None;
            }
            let end = (i..self.s.len())
                .find(|&k| self.s[k] == '\n')
                .unwrap_or(self.s.len());
            let line: String = self.s[i..end].iter().collect();
            if !h.quoted && line.ends_with('\\') {
                // The shell joins it with the next line, which this
                // scanner does not follow (R7).
                return None;
            }
            let line = if h.strip {
                line.trim_start_matches('\t')
            } else {
                line.as_str()
            };
            i = (end + 1).min(self.s.len());
            if line == h.delim {
                return Some(i);
            }
        }
    }

    /// The next word is a redirection target.
    fn begin_redirect(&mut self) -> Option<()> {
        if self.redirect_target {
            return None;
        }
        self.redirect_target = true;
        while matches!(self.peek(0), Some(' ' | '\t')) {
            self.i += 1;
        }
        match self.peek(0) {
            None | Some('\n' | ';' | '&' | '|' | '<' | '>' | ')') => None,
            _ => Some(()),
        }
    }

    fn redirect(&mut self, c: char) -> Option<()> {
        // A word of digits right before the operator is a file descriptor.
        let mut fd = None;
        if self.word.started
            && !self.word.quoted
            && !self.word.unresolvable
            && self.word.raw.chars().all(|d| d.is_ascii_digit())
        {
            fd = Some(std::mem::take(&mut self.word).raw);
        }
        if c == '>'
            && fd
                .as_deref()
                .is_none_or(|f| f.parse::<u64>().ok() == Some(1))
        {
            self.cmd.stdout_redirected = true;
        }
        let next = self.peek(1);
        self.end_word()?;
        if c == '>' && next != Some('&') && next != Some('(') {
            self.write_redirect_target = true;
        }
        if next == Some('(') {
            // Process substitution: an argument that is not static.
            let end = self.paren_end(self.i + 1)?;
            self.push_span(self.i, end);
            self.word.unresolvable = true;
            self.i = end;
            return Some(());
        }
        if c == '<' && next == Some('<') {
            if self.peek(2) == Some('<') {
                self.i += 3;
                return self.begin_redirect();
            }
            self.i += 2;
            let strip = self.peek(0) == Some('-');
            if strip {
                self.i += 1;
            }
            while matches!(self.peek(0), Some(' ' | '\t')) {
                self.i += 1;
            }
            let start = self.i;
            while self
                .peek(0)
                .is_some_and(|c| !matches!(c, ' ' | '\t' | '\n' | ';' | '&' | '|' | '<' | '>'))
            {
                self.i += 1;
            }
            let raw: String = self.s[start..self.i].iter().collect();
            let delim = shell_words::split(&raw).ok()?.pop()?;
            if delim.is_empty() || raw.contains('$') || raw.contains('`') {
                return None;
            }
            let quoted = raw.contains(['\'', '"', '\\']);
            self.heredocs.push(Heredoc {
                delim,
                strip,
                quoted,
            });
            return Some(());
        }
        self.i += 1;
        if matches!(self.peek(0), Some('>' | '&' | '|')) && c == '>'
            || matches!(self.peek(0), Some('&' | '>')) && c == '<'
        {
            self.i += 1;
        }
        self.begin_redirect()
    }

    fn single_quote_end(&self, i: usize) -> Option<usize> {
        (i + 1..self.s.len())
            .find(|&k| self.s[k] == '\'')
            .map(|k| k + 1)
    }

    /// The end of a `"…"` starting at `i`, and whether it expands.
    fn double_quote_end(&self, i: usize) -> Option<(usize, bool)> {
        let mut k = i + 1;
        let mut expands = false;
        while let Some(&c) = self.s.get(k) {
            match c {
                '"' => return Some((k + 1, expands)),
                '\\' => k += 2,
                '`' => {
                    expands = true;
                    k = self.backtick_end(k)?;
                }
                '$' => match self.s.get(k + 1) {
                    Some('(' | '{')
                    | Some('a'..='z' | 'A'..='Z' | '0'..='9' | '_')
                    | Some('@' | '*' | '#' | '?' | '$' | '!' | '-') => {
                        expands = true;
                        k = self.dollar_end(k)?;
                    }
                    _ => k += 1,
                },
                _ => k += 1,
            }
        }
        None
    }

    /// The end of a `$…` expansion starting at `i`.
    fn dollar_end(&self, i: usize) -> Option<usize> {
        match self.s.get(i + 1) {
            Some('(') => self.paren_end(i + 1),
            Some('{') => self.brace_end(i + 1),
            // `$"…"`: a translated double-quoted string (R7).
            Some('"') => self.double_quote_end(i + 1).map(|(end, _)| end),
            Some('\'') => {
                // ANSI-C quoting: `\'` does not end it.
                let mut k = i + 2;
                while let Some(&c) = self.s.get(k) {
                    match c {
                        '\\' => k += 2,
                        '\'' => return Some(k + 1),
                        _ => k += 1,
                    }
                }
                None
            }
            Some(c) if c.is_ascii_alphabetic() || *c == '_' => {
                let mut k = i + 1;
                while self
                    .s
                    .get(k)
                    .is_some_and(|c| c.is_ascii_alphanumeric() || *c == '_')
                {
                    k += 1;
                }
                Some(k)
            }
            Some(_) => Some(i + 2),
            None => Some(i + 1),
        }
    }

    fn backtick_end(&self, i: usize) -> Option<usize> {
        let mut k = i + 1;
        while let Some(&c) = self.s.get(k) {
            match c {
                '\\' => k += 2,
                '`' => return Some(k + 1),
                _ => k += 1,
            }
        }
        None
    }

    /// The end of a `{…}` starting at `i`, quotes respected.
    fn brace_end(&self, i: usize) -> Option<usize> {
        let mut depth = 0usize;
        let mut k = i;
        while let Some(&c) = self.s.get(k) {
            match c {
                '{' => {
                    depth += 1;
                    k += 1;
                }
                '}' => {
                    depth -= 1;
                    k += 1;
                    if depth == 0 {
                        return Some(k);
                    }
                }
                '\\' => k += 2,
                '\'' => k = self.single_quote_end(k)?,
                '"' => k = self.double_quote_end(k)?.0,
                '$' => k = self.dollar_end(k)?,
                '`' => k = self.backtick_end(k)?,
                _ => k += 1,
            }
        }
        None
    }

    /// The end of a `(…)` starting at `i`: quotes, nested expansions,
    /// comments and heredoc bodies inside are skipped.
    fn paren_end(&self, i: usize) -> Option<usize> {
        let mut depth = 0usize;
        let mut k = i;
        let mut heredocs: Vec<Heredoc> = Vec::new();
        let mut word_start = true;
        while let Some(&c) = self.s.get(k) {
            let starts = word_start;
            word_start = matches!(c, ' ' | '\t' | '\n' | ';' | '&' | '|' | '(');
            match c {
                '(' => {
                    depth += 1;
                    k += 1;
                }
                ')' => {
                    depth -= 1;
                    k += 1;
                    if depth == 0 {
                        return Some(k);
                    }
                }
                '\n' => {
                    k += 1;
                    for h in std::mem::take(&mut heredocs) {
                        k = self.skip_heredoc_body(k, &h)?;
                    }
                }
                '#' if starts => {
                    while self.s.get(k).is_some_and(|c| *c != '\n') {
                        k += 1;
                    }
                }
                '<' if self.s.get(k + 1) == Some(&'<') && self.s.get(k + 2) != Some(&'<') => {
                    k += 2;
                    let strip = self.s.get(k) == Some(&'-');
                    if strip {
                        k += 1;
                    }
                    while matches!(self.s.get(k), Some(' ' | '\t')) {
                        k += 1;
                    }
                    let start = k;
                    while self
                        .s
                        .get(k)
                        .is_some_and(|c| !matches!(c, ' ' | '\t' | '\n' | ';' | '&' | '|' | ')'))
                    {
                        k += 1;
                    }
                    let raw: String = self.s[start..k].iter().collect();
                    let delim = shell_words::split(&raw).ok()?.pop()?;
                    if delim.is_empty() {
                        return None;
                    }
                    let quoted = raw.contains(['\'', '"', '\\']);
                    heredocs.push(Heredoc {
                        delim,
                        strip,
                        quoted,
                    });
                }
                '<' if self.s.get(k + 1) == Some(&'<') => k += 3,
                '\\' => k += 2,
                '\'' => k = self.single_quote_end(k)?,
                '"' => k = self.double_quote_end(k)?.0,
                '`' => k = self.backtick_end(k)?,
                '$' if self.s.get(k + 1) == Some(&'{') => k = self.brace_end(k + 1)?,
                _ => k += 1,
            }
        }
        None
    }
}
