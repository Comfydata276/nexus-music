#!/usr/bin/env python3
"""Finds a RefCell of the controller borrowed twice at once, before a person does.

    python3 scripts/borrow-audit.py              the app's source (src/), from the repository's root
    python3 scripts/borrow-audit.py --self-test  the script itself, on the shape it exists for

Run by scripts/check, and so by the release and by the check on GitHub.

The fault. The app's state is in `RefCell`s on the controller. A borrow taken in the head
of a `match` is held until the match ends; if an arm then calls something that borrows the
same cell for writing, the app stops there, and the released app is built to close when
that happens (`panic = "abort"`). 0.40.9 and every version before it did exactly this when
a linked device changed another PC's volume, or a guest allowed to steer pressed Shuffle or
Repeat: the request's handler read a setting in the head of the match that carried the
request out, and those arms write the settings. Nothing in the compiler or the tests saw
it, because it only happens when the request arrives.

What this looks at: every place a cell of the controller is borrowed while a method of the
controller is called, in three shapes:

  A  a borrow in the head of a `match`, `if let`, `while let` or `for`
     (a temporary there lives to the end of the whole statement);
  B  a borrow bound by `let` (alive to the end of its block, or to `drop`);
  C  a borrow and a call in one statement (the temporary lives to the statement's end).

For each, it works out what the methods called reach in the same cell, to any depth,
leaving out what runs later (a closure posted to the UI thread, or handed to a timer, a
pool, a request or a callback of the window). It is a conflict if the cell is held for
writing and a call reaches it at all, or held for reading and a call writes it.

Its two limits:

  1. It follows a cell only when it is reached as `self.<cell>`, `ctl.<cell>`,
     `this.<cell>` or `controller.<cell>`. A cell reached by another name (a reference
     kept in a variable, a cell inside another struct's own state, as `link.rs` has) is not
     seen: such code has to be read.
  2. In shape C it reads a statement of at most twelve lines. A longer one is not seen.

And three shapes of the same fault that it does not look for at all (the review of
0.40.10 found none of them in the app; they are known, accepted, and to be read for):

  3. A borrow held while a closure made in the same function is called there and then
     (`let apply = || self.settings.borrow_mut()...; apply()`): the closure's body is
     read as something that runs later.
  4. A borrow that a helper hands back (`fn settings(&self) -> Ref<Settings>`): the
     caller holds the cell and no `borrow()` is written where it does.
  5. The cell borrowed again directly, not through a method, inside the statement that
     holds it: `for x in self.cell.borrow().iter() { self.cell.borrow_mut()... }`. Only
     calls are followed from a held borrow.

So too anything the window calls back into at once, from inside a call that holds a
borrow: a callback is taken to run later, which is what callbacks here do.

It reads the source as text, so it is quick and needs no build; and for the same reason
it can be wrong. Where it reports something that is not a fault, change the code so that
the borrow ends before the call (read the value into a `let` of its own) rather than
teach the script an exception: that is the fix for the real fault too.
"""
import glob
import os
import re
import sys
import tempfile

RECEIVER = r'\b(?:self|ctl|this|controller)'
ACCESS = re.compile(RECEIVER + r'\.(\w+(?:\.\w+)*?)\.(borrow_mut|borrow|replace|take)\(')
CALL = re.compile(RECEIVER + r'\.(\w+)\(')
HEAD = re.compile(r'\b(match|if let|while let|for)\b')
BOUND = re.compile(r'^(\s*)let (?:mut )?(\w+)(?:: [^=]+)? = (?:&mut \*|&\*|&)?' + RECEIVER[2:] + r'\.(\w+(?:\.\w+)*?)\.(borrow|borrow_mut)\(\);\s*(?://.*)?$')
TEMPORARY = re.compile(RECEIVER + r'\.(\w+(?:\.\w+)*?)\.(borrow_mut|borrow)\(\)')
LATER = re.compile(r'(?:\bpost|\.start|\bspawn|\.spawn|\.request|\.on_\w+|invoke_from_event_loop|single_shot|\.confirm_action)\(')
MOST_LINES = 12
RAW_STR = re.compile(r'[bc]?r(#*)"')
VIS = r'(?:pub(?:\([^)]*\))?\s+)?'
BLOCK_ITEM = re.compile(VIS + r'(?:(?:default|const|async|unsafe|extern(?:\s+"[^"]*")?)\s+)*(?:fn|mod|impl|struct|enum|trait|union|if|for|while|loop|match)\b')
SEMI_ITEM = re.compile(VIS + r'(?:let|use|const|static|type)\b')
ELSE_KW = re.compile(r'else\b')
IN_KW = re.compile(r'in\b')
MOD_DECL = re.compile(r'^\s*(?:pub(?:\([^)]*\))?\s+)?mod\s+(\w+)\s*;')
MOD_INLINE = re.compile(r'^\s*(?:pub(?:\([^)]*\))?\s+)?mod\s+(\w+)\s*\{')


def _skip_ws_and_comments(text, pos):
    """Advance past whitespace and `//` or nested `/* ... */` comments."""
    end = len(text)
    while pos < end:
        ch = text[pos]
        if ch in ' \t\r\n':
            pos += 1
        elif ch == '/' and text.startswith('//', pos):
            nl = text.find('\n', pos)
            pos = end if nl == -1 else nl + 1
        elif ch == '/' and text.startswith('/*', pos):
            depth = 1
            pos += 2
            while pos < end and depth:
                if text.startswith('/*', pos):
                    depth += 1
                    pos += 2
                elif text.startswith('*/', pos):
                    depth -= 1
                    pos += 2
                else:
                    pos += 1
            if depth:
                return end
        else:
            break
    return pos


def _skip_string_or_char(text, pos):
    """If `text[pos:]` starts a Rust string or char literal, return the index after it; else `pos`."""
    end = len(text)
    ch = text[pos]
    ident_prev = pos > 0 and (text[pos - 1].isalnum() or text[pos - 1] == '_')
    if ch in 'rbc' and not ident_prev:
        raw = RAW_STR.match(text, pos)
        if raw:
            closing = '"' + raw.group(1)
            found = text.find(closing, raw.end())
            return end if found == -1 else found + len(closing)
    if ch == '"' or (ch in 'bc' and not ident_prev and pos + 1 < end and text[pos + 1] == '"'):
        pos += 1 if ch == '"' else 2
        while pos < end:
            if text[pos] == '\\':
                pos += 2
            elif text[pos] == '"':
                return pos + 1
            else:
                pos += 1
        return end
    start = pos
    if ch == 'b' and not ident_prev and pos + 1 < end and text[pos + 1] == "'":
        pos += 1
    if text[pos] == "'":
        if pos + 1 < end and text[pos + 1] == '\\':
            q = pos + 2
            while q < end and text[q] != "'" and text[q] != '\n':
                q += 1
            if q < end and text[q] == "'":
                return q + 1
        elif pos + 2 < end and text[pos + 1] != "'" and text[pos + 1] != '\n' and text[pos + 2] == "'":
            return pos + 3
        return start
    return start


def _brace_balance(lines):
    """Net `{` minus `}` count outside comments and string/char literals."""
    text = '\n'.join(lines)
    pos, end, depth = 0, len(text), 0
    while pos < end:
        ch = text[pos]
        if ch == '/' and (text.startswith('//', pos) or text.startswith('/*', pos)):
            pos = _skip_ws_and_comments(text, pos)
            continue
        if ch in '"\'rbc':
            after = _skip_string_or_char(text, pos)
            if after != pos:
                pos = after
                continue
        if ch == '{':
            depth += 1
        elif ch == '}':
            depth -= 1
        pos += 1
    return depth


def strip_cfg_test(lines):
    """Blank out only each item guarded by `#[cfg(test)]`, keeping original line numbers.

    Returns `(masked_lines, read_lines, cut_short_reason)`. `cut_short_reason` is `None` unless
    a `#[cfg(test)]` item failed to close cleanly or broke the file's brace balance.
    """
    text = '\n'.join(lines)
    total = len(lines)
    line_starts = []
    offset = 0
    for line in lines:
        line_starts.append(offset)
        offset += len(line) + 1
    end = len(text)

    def find_item_end(start_line):
        pos = line_starts[start_line]
        # Skip `#[cfg(test)]` and any stacked attributes like `#[test]` or `#[track_caller]`.
        while True:
            pos = _skip_ws_and_comments(text, pos)
            if pos < end and text.startswith('#[', pos):
                pos += 2
                depth = 1
                while pos < end and depth:
                    pos = _skip_ws_and_comments(text, pos)
                    if pos >= end:
                        return total - 1, f'unclosed attribute at line {start_line + 1}'
                    after = _skip_string_or_char(text, pos)
                    if after != pos:
                        pos = after
                        continue
                    if text[pos] == '[':
                        depth += 1
                    elif text[pos] == ']':
                        depth -= 1
                    pos += 1
            else:
                break
        if pos >= end:
            return total - 1, f'`#[cfg(test)]` at line {start_line + 1} has no following item'

        is_block_item = bool(BLOCK_ITEM.match(text, pos))
        needs_semi = (not is_block_item) and bool(SEMI_ITEM.match(text, pos))

        paren = brace = angle = 0
        closed = False
        while pos < end:
            ch = text[pos]
            if ch in ' \t\r\n':
                pos += 1
                continue
            if ch == '/' and (text.startswith('//', pos) or text.startswith('/*', pos)):
                pos = _skip_ws_and_comments(text, pos)
                continue
            if ch in '"\'rbc':
                after = _skip_string_or_char(text, pos)
                if after != pos:
                    pos = after
                    continue
            if ch in '([':
                paren += 1
                pos += 1
                continue
            if ch in ')]':
                if paren > 0:
                    paren -= 1
                    pos += 1
                    continue
                pos -= 1
                closed = True
                break
            if ch == '{':
                brace += 1
                pos += 1
                continue
            if ch == '}':
                if brace > 0:
                    brace -= 1
                    pos += 1
                    if brace == 0 and paren == 0:
                        if needs_semi:
                            continue
                        nxt = _skip_ws_and_comments(text, pos)
                        if nxt < end and ELSE_KW.match(text, nxt):
                            continue
                        if nxt < end and text[nxt] in '.?':
                            continue
                        if nxt < end and text[nxt] in ';,':
                            pos = nxt + 1
                        closed = True
                        break
                    continue
                pos -= 1
                closed = True
                break
            if paren == 0 and brace == 0:
                if not is_block_item and not needs_semi:
                    if (ch == '<'
                            and not (pos > 0 and text[pos - 1] == ' ' and pos + 1 < end and text[pos + 1] == ' ')
                            and not text.startswith('<=', pos) and not text.startswith('<<', pos)):
                        angle += 1
                        pos += 1
                        continue
                    if ch == '>' and angle > 0 and not (pos > 0 and text[pos - 1] in '-='):
                        angle -= 1
                        pos += 1
                        continue
                if ch == ';':
                    pos += 1
                    closed = True
                    break
                if ch == ',' and not is_block_item and not needs_semi and angle == 0:
                    pos += 1
                    closed = True
                    break
            pos += 1

        if not closed or brace != 0 or paren != 0:
            return total - 1, f'unterminated `#[cfg(test)]` item starting at line {start_line + 1}'

        end_pos = max(line_starts[start_line], min(pos - 1, end - 1))
        lo, hi = start_line, total - 1
        while lo < hi:
            mid = (lo + hi + 1) // 2
            if line_starts[mid] <= end_pos:
                lo = mid
            else:
                hi = mid - 1
        return lo, None

    masked = list(lines)
    skipped = 0
    spans = []
    reason = None
    i = 0
    while i < total:
        if lines[i].strip().startswith('#[cfg(test)]'):
            stop, err = find_item_end(i)
            spans.append((i, stop))
            if err:
                reason = err
                for k in range(i, stop + 1):
                    masked[k] = ''
                skipped += stop - i + 1
                break
            for k in range(i, stop + 1):
                masked[k] = ''
            skipped += stop - i + 1
            i = stop + 1
        else:
            i += 1

    if reason is None and len(masked) != total:
        reason = f'read only {len(masked)} of {total} lines'
    if reason is None and skipped and _brace_balance(masked) != _brace_balance(lines):
        reason = 'brace balance changed after skipping `#[cfg(test)]` items'
    return masked, total - skipped, reason, spans


def _module_dir(rel):
    """Directory where child modules declared with `mod x;` in `rel` live."""
    base = os.path.basename(rel)
    if base in ('main.rs', 'lib.rs', 'mod.rs'):
        return os.path.dirname(rel)
    return rel[:-3]


def _skipped_mod_refs(lines_chunk):
    """External `mod x;` declarations inside a skipped `#[cfg(test)]` span, tracking inline `mod` nesting."""
    refs = []
    mod_stack = []
    depth = 0
    for idx, line in enumerate(lines_chunk):
        decl = MOD_DECL.match(line)
        if decl:
            refs.append((idx, [name for name, _ in mod_stack] + [decl.group(1)]))
        inline = MOD_INLINE.match(line)
        if inline:
            mod_stack.append((inline.group(1), depth))
        depth += _brace_balance([line])
        while mod_stack and depth <= mod_stack[-1][1]:
            mod_stack.pop()
    return refs


def _head_and_body(lines, start_line, start_col, kind):
    """Return `(head, body)` for a `match`, `if let`, `while let` or `for` starting at `(start_line, start_col)`.

    The head ends at this statement's own opening `{` (after `=` for `if let`/`while let`,
    after `in` for `for`), and the body runs from that `{` to its matching `}`.
    """
    if '//' in lines[start_line][:start_col]:
        return None
    if kind == 'for' and re.match(r'^\s*(?:unsafe\s+)?impl\b', lines[start_line]):
        return None
    window_lines = [lines[start_line][start_col:]] + lines[start_line + 1:min(len(lines), start_line + 9)]
    window = '\n'.join(window_lines)
    end = len(window)
    pos = len(kind)
    paren = 0
    brace = 0
    ready = (kind == 'match')
    body_offset = None
    while pos < end:
        ch = window[pos]
        if ch in ' \t\r\n':
            pos += 1
            continue
        if ch == '/' and (window.startswith('//', pos) or window.startswith('/*', pos)):
            pos = _skip_ws_and_comments(window, pos)
            continue
        if ch in '"\'rbc':
            after = _skip_string_or_char(window, pos)
            if after != pos:
                pos = after
                continue
        if ch in '([':
            paren += 1
            pos += 1
            continue
        if ch in ')]':
            if paren > 0:
                paren -= 1
            pos += 1
            continue
        if not ready and paren == 0:
            if kind in ('if let', 'while let') and brace == 0 and ch == '=':
                prev = window[pos - 1] if pos > 0 else ''
                nxt = window[pos + 1] if pos + 1 < end else ''
                if prev not in '=!<>' and nxt not in '=>':
                    ready = True
                    pos += 1
                    continue
            elif kind == 'for' and brace == 0 and ch == 'i' and IN_KW.match(window, pos):
                prev = window[pos - 1] if pos > 0 else ' '
                if not (prev.isalnum() or prev == '_'):
                    ready = True
                    pos += 2
                    continue
        if ch == '{':
            if ready and paren == 0 and brace == 0:
                body_offset = pos
                break
            brace += 1
            pos += 1
            continue
        if ch == '}':
            if brace > 0:
                brace -= 1
                pos += 1
                continue
            return None
        if ch == ';' and paren == 0 and brace == 0:
            return None
        pos += 1

    if body_offset is None:
        return None

    head = window[:body_offset]
    # Locate `(body_line, body_col)` in `lines` and extract the matched `{ ... }` body.
    prefix = window[:body_offset]
    rel_line = prefix.count('\n')
    body_line = start_line + rel_line
    body_col = (start_col + body_offset) if rel_line == 0 else (body_offset - prefix.rfind('\n') - 1)
    tail_lines = [lines[body_line][body_col:]] + lines[body_line + 1:]
    tail = '\n'.join(tail_lines)
    p, tail_end, depth = 0, len(tail), 0
    while p < tail_end:
        ch = tail[p]
        if ch == '/' and (tail.startswith('//', p) or tail.startswith('/*', p)):
            p = _skip_ws_and_comments(tail, p)
            continue
        if ch in '"\'rbc':
            after = _skip_string_or_char(tail, p)
            if after != p:
                p = after
                continue
        if ch == '{':
            depth += 1
        elif ch == '}':
            depth -= 1
            if depth == 0:
                return head, tail[:p + 1]
        p += 1
    return head, tail


def now_only(text):
    """The text without what is handed to something that runs it later."""
    out, at = [], 0
    while True:
        found = LATER.search(text, at)
        if not found:
            out.append(text[at:])
            return ''.join(out)
        out.append(text[at:found.end()])
        depth, end = 1, found.end()
        while end < len(text) and depth:
            depth += (text[end] == '(') - (text[end] == ')')
            end += 1
        out.append(')')
        at = end


def block(lines, first):
    """The lines from `first` to the end of the block that opens there."""
    depth, started, out = 0, False, []
    for line in lines[first:]:
        out.append(line)
        depth += line.count('{') - line.count('}')
        started = started or '{' in line
        if started and depth <= 0:
            break
    return out


class Source:
    def __init__(self, root):
        raw_files = {}
        stripped = {}
        for path in sorted(glob.glob(os.path.join(root, 'src', '**', '*.rs'), recursive=True)):
            rel = os.path.relpath(path, root).replace(os.sep, '/')
            lines = open(path, encoding='utf-8').read().split('\n')
            raw_files[rel] = lines
            # (Tests are not the app: skip only each item guarded by #[cfg(test)].)
            stripped[rel] = strip_cfg_test(lines)

        test_files = set()
        missing_mods = []
        for rel, (_, _, _, spans) in stripped.items():
            base = _module_dir(rel)
            lines = raw_files[rel]
            for start, stop in spans:
                for off, parts in _skipped_mod_refs(lines[start:stop + 1]):
                    prefix = '/'.join(p for p in [base, *parts] if p)
                    rs = prefix + '.rs'
                    mod_rs = prefix + '/mod.rs'
                    sub = prefix + '/'
                    matched = [f for f in raw_files if f == rs or f == mod_rs or f.startswith(sub)]
                    if not matched:
                        missing_mods.append((rel, f'missing test module `{"/".join(parts)}` at line {start + off + 1} (expected {rs} or {mod_rs})'))
                    else:
                        test_files.update(matched)

        self.files = {}
        self.counts = {}
        self.test_counts = {}
        self.cut_short = list(missing_mods)
        for rel, lines in raw_files.items():
            if rel in test_files:
                self.test_counts[rel] = len(lines)
                continue
            masked, read_lines, reason, _ = stripped[rel]
            self.files[rel] = masked
            self.counts[rel] = (read_lines, len(lines))
            if reason is not None:
                self.cut_short.append((rel, reason))

        self.bodies = {}
        for lines in self.files.values():
            for n, line in enumerate(lines):
                named = re.match(r'\s*(?:pub(?:\([a-z]+\))? )?fn (\w+)', line)
                if named:
                    self.bodies.setdefault(named.group(1), []).append('\n'.join(block(lines, n)[1:]))
        self.reached = {}

    def reach(self, method, under=frozenset()):
        """Each cell the method touches, itself or through what it calls: 'w' or 'r'."""
        if method in self.reached:
            return self.reached[method]
        if method in under or method not in self.bodies:
            return {}
        out = {}
        for body in self.bodies[method]:
            body = now_only(body)
            for cell, how in ACCESS.findall(body):
                out[cell] = 'w' if how != 'borrow' or out.get(cell) == 'w' else 'r'
            for called in CALL.findall(body):
                for cell, how in self.reach(called, under | {method}).items():
                    out[cell] = 'w' if how == 'w' or out.get(cell) == 'w' else 'r'
        if not under:
            self.reached[method] = out
        return out

    def conflicts(self, cell, held, text):
        found = set()
        for called in CALL.findall(now_only(text)):
            how = self.reach(called).get(cell)
            if how and (held == 'borrow_mut' or how == 'w'):
                found.add(f'{called}() {"writes" if how == "w" else "reads"} it')
        return sorted(found)

    def audit(self):
        found = []
        for path, lines in self.files.items():
            for n, line in enumerate(lines):
                if line.strip().startswith('//'):
                    continue
                where = f'{path}:{n + 1}'
                holding = lambda how: 'writing' if how == 'borrow_mut' else 'reading'
                # A: in the head of a match, if let, while let or for.
                handled_head = False
                for head_at in HEAD.finditer(line):
                    split = _head_and_body(lines, n, head_at.start(), head_at.group(1))
                    if split is None:
                        continue
                    head, body = split
                    held = TEMPORARY.findall(head)
                    if held:
                        for cell, how in held:
                            for conflict in self.conflicts(cell, how, head + body):
                                found.append(f'{where}: `{cell}` is held for {holding(how)} by the head of this `{head_at.group(1)}`, to its end: {conflict}')
                        handled_head = True
                        break
                if handled_head:
                    continue
                # B: bound by let.
                bound = BOUND.match(line)
                if bound:
                    indent, name, cell, how = len(bound.group(1)), bound.group(2), bound.group(3), bound.group(4)
                    alive = []
                    for after in lines[n + 1:]:
                        if after.strip() and len(after) - len(after.lstrip()) < indent:
                            break
                        if re.search(rf'\bdrop\({name}\)', after):
                            break
                        if not after.strip().startswith('//'):
                            alive.append(after)
                    for conflict in self.conflicts(cell, how, '\n'.join(alive)):
                        found.append(f'{where}: `{cell}` is held for {holding(how)} as `{name}`, to the end of its block: {conflict}')
                    continue
                # C: in one statement.
                if TEMPORARY.search(line):
                    last, statement = n, line
                    while not re.search(r'[;{}]\s*(//.*)?$', statement) and last + 1 < len(lines) and last - n < MOST_LINES:
                        last += 1
                        statement += '\n' + lines[last]
                    for cell, how in sorted(set(TEMPORARY.findall(statement))):
                        for conflict in self.conflicts(cell, how, statement):
                            found.append(f'{where}: `{cell}` is borrowed for {holding(how)} in a statement that also calls it: {conflict}')
        return sorted(set(found))


# ---- the script's own test --------------------------------------------------------------------

# The shape 0.40.9 had, cut down: a request is carried out by a match whose head reads the
# settings, and whose arms reach, two calls down, something that writes them.
AS_IT_WAS = '''
impl Controller {
    fn jam_asked(self: &Rc<Self>, action: &str, data: &Value) {
        let done = match answer(session, own, self.settings.borrow().jam_guests_control, action) {
            Answer::No(why) => Err(why.to_string()),
            Answer::Do { steer } => match action {
                "volume" => {
                    self.set_volume(data["to"].as_f64().unwrap_or(1.0) as f32);
                    Ok(json!({}))
                }
                "shuffle" | "repeat" => self.jam_control(action, data).map(|()| json!({})),
                _ => Err(NOT_FOR_GUESTS.to_string()),
            },
        };
    }

    fn jam_control(self: &Rc<Self>, action: &str, data: &Value) -> Result<(), String> {
        match action {
            "shuffle" => self.set_shuffle(data["on"].as_bool() == Some(true)),
            _ => self.set_repeat(0),
        }
        Ok(())
    }

    pub fn set_volume(self: &Rc<Self>, volume: f32) {
        self.settings.borrow_mut().volume = volume;
        self.save_settings_soon();
    }

    pub fn set_shuffle(self: &Rc<Self>, on: bool) {
        self.settings.borrow_mut().shuffle = on;
    }

    pub fn set_repeat(self: &Rc<Self>, mode: u8) {
        self.settings.borrow_mut().repeat = mode;
    }

    fn save_settings_soon(&self) {
        // (What a timer runs later borrows nothing now.)
        self.save_timer.start(slint::TimerMode::SingleShot, SETTLE, || {
            with(|ctl| ctl.settings.borrow_mut().saved = true);
        });
    }
}
'''
# As it was mended: the setting is read into a value of its own first.
AS_MENDED = AS_IT_WAS.replace(
    'let done = match answer(session, own, self.settings.borrow().jam_guests_control, action) {',
    'let guests_control = self.settings.borrow().jam_guests_control;\n        let done = match answer(session, own, guests_control, action) {',
)
# The other two shapes, each with one fault and one place that is no fault.
OTHER_SHAPES = '''
impl Controller {
    fn bound(&self) {
        let pb = self.playback.borrow();
        self.sync_transport();
        self.stop();
    }

    fn bound_and_dropped(&self) {
        let pb = self.playback.borrow();
        let playing = pb.playing;
        drop(pb);
        self.stop();
    }

    fn one_statement(&self) {
        self.show(self.playback.borrow().position, self.stop());
    }

    fn read_twice(&self) {
        self.show(self.playback.borrow().position, self.sync_transport());
    }

    fn held_for_writing(&self) {
        if let Some(song) = self.playback.borrow_mut().current.as_mut() {
            self.sync_transport();
        }
    }

    fn stop(&self) {
        self.playback.borrow_mut().playing = false;
    }

    fn sync_transport(&self) {
        let playing = self.playback.borrow().playing;
    }

    fn show(&self, position: f64, _: ()) {}
}
'''

# A test-only field above a real fault: skipping the field must not cut the rest of the file.
TEST_FIELD_ABOVE = '''
struct Controller {
    #[cfg(test)]
    pub(crate) tray_updates: Cell<usize>,
    playback: RefCell<Playback>,
}

impl Controller {
    fn fault_below_test_field(&self) {
        let pb = self.playback.borrow();
        self.stop();
    }

    fn stop(&self) {
        self.playback.borrow_mut().playing = false;
    }
}
'''

# A test-only module (with its own test-only borrow) above a real fault: only the real fault
# below the module is reported.
TEST_MODULE_ABOVE = '''
#[cfg(test)]
mod test_loop {
    impl Controller {
        fn test_only_conflict(&self) {
            let pb = self.playback.borrow();
            self.stop();
        }
    }
}

impl Controller {
    fn fault_below_test_mod(&self) {
        let pb = self.playback.borrow();
        self.stop();
    }

    fn stop(&self) {
        self.playback.borrow_mut().playing = false;
    }
}
'''

# Test-only use, function and if statement above a real fault: only those items are skipped.
TEST_OTHER_ITEMS_ABOVE = '''
#[cfg(test)]
use std::cell::Cell;

impl Controller {
    #[cfg(test)]
    fn test_only_helper(&self) -> Result<(u32, u32), String> {
        let pb = self.playback.borrow();
        self.stop();
        Ok((0, 0))
    }

    fn fault_below_test_if(&self) {
        #[cfg(test)]
        if true {
            let pb = self.playback.borrow();
            self.stop();
        }
        let pb = self.playback.borrow();
        self.stop();
    }

    fn stop(&self) {
        self.playback.borrow_mut().playing = false;
    }
}
'''

# C-13: calling save_settings_soon() while settings is held must produce no report, because
# save_settings_soon() only touches settings inside a timer callback that runs later.
SAVED_LATER = '''
impl Controller {
    fn save_while_holding_settings(&self) {
        let settings = self.settings.borrow();
        let _volume = settings.volume;
        self.save_settings_soon();
    }

    fn save_settings_soon(&self) {
        self.save_timer.start(slint::TimerMode::SingleShot, SETTLE, || {
            with(|ctl| ctl.settings.borrow_mut().saved = true);
        });
    }
}
'''

# A fault under #[cfg(not(test))] is app code and must still be reported.
CFG_NOT_TEST = '''
impl Controller {
    #[cfg(not(test))]
    fn app_only_fault(&self) {
        let pb = self.playback.borrow();
        self.stop();
    }

    fn stop(&self) {
        self.playback.borrow_mut().playing = false;
    }
}
'''

# Mend B: two distinct RefCell fields under the same parent struct must not conflict, while
# borrowing the SAME sub-cell twice must still be reported with its full path.
DIFFERENT_SUBCELLS = '''
impl Controller {
    fn distinct_subcells(&self) {
        let _ = self.guest.aims.borrow_mut().own_music(self.in_a_jam());
    }

    fn in_a_jam(&self) -> bool {
        self.guest.shown.borrow().stage == 1
    }
}
'''

SAME_SUBCELL = '''
impl Controller {
    fn colliding_subcell(&self) {
        let _ = self.guest.aims.borrow_mut().own_music(self.peek_aims());
    }

    fn peek_aims(&self) -> bool {
        self.guest.aims.borrow().ready
    }
}
'''

# Mend C: a one-line `if let` ends at its own `{ ... }`, not at a following plain `if` or next fn;
# a one-line `if let` (or one with a struct pattern `Foo { a }`) that DOES conflict is reported.
ONE_LINE_IF_LET_SAFE = '''
impl Controller {
    fn after_one_line_if_let(&self, waits: Option<u32>) {
        if let Some(ticket) = waits { return self.reveal(ticket); }
        if *self.query.borrow() == 1 {
            self.redraw();
        }
    }

    fn sample_volume(&self, volume: f32) {
        if let Some(engine) = &*self.sampling.engine.borrow() { engine.set_volume(volume); }
    }

    fn sample_over(&self) {
        self.do_samples();
    }

    fn reveal(&self, _: u32) {}
    fn redraw(&self) {
        self.query.borrow_mut().clear();
    }
    fn do_samples(&self) {
        self.sampling.engine.borrow_mut().take();
    }
}
'''

ONE_LINE_IF_LET_FAULT = '''
impl Controller {
    fn one_line_conflict(&self) {
        if let Some(x) = self.playback.borrow().current.as_ref() { self.stop(); }
    }

    fn struct_pattern_head_conflict(&self) {
        if let Foo { a } = self.playback.borrow().current {
            self.stop();
        }
    }

    fn stop(&self) {
        self.playback.borrow_mut().playing = false;
    }
}
'''

# Mend C (head call): a call made inside the head itself while a cell is borrowed there.
HEAD_CALL_FAULT = '''
impl Controller {
    fn call_in_head(&self) {
        match self.decide(self.settings.borrow().guests) {
            _ => {}
        }
    }

    fn decide(&self, _: bool) -> bool {
        self.settings.borrow_mut().guests = false;
        true
    }
}
'''

# Mend D: confirm_action stores its closure for later (no conflict with downloads), while its own
# synchronous body (writing `prompt`) still conflicts if `prompt` is held at the call site.
CONFIRM_ACTION_LATER = '''
impl Controller {
    fn confirm_remove(&self) {
        let downloads = self.downloads.borrow();
        let _n = downloads.len();
        self.confirm_action("Remove?", "All", "Remove", |ctl| ctl.remove_all_downloads());
    }

    fn confirm_action(&self, _: &str, _: &str, _: &str, _: impl FnOnce(&Self)) {
        *self.prompt.borrow_mut() = Some(1);
    }

    fn remove_all_downloads(&self) {
        self.downloads.borrow_mut().clear();
    }
}
'''

CONFIRM_ACTION_SYNC_FAULT = '''
impl Controller {
    fn confirm_while_holding_prompt(&self) {
        let prompt = self.prompt.borrow();
        let _ = prompt.is_some();
        self.confirm_action("Remove?", "All", "Remove", |ctl| ctl.remove_all_downloads());
    }

    fn confirm_action(&self, _: &str, _: &str, _: &str, _: impl FnOnce(&Self)) {
        *self.prompt.borrow_mut() = Some(1);
    }

    fn remove_all_downloads(&self) {
        self.downloads.borrow_mut().clear();
    }
}
'''


# An unclosed #[cfg(test)] item cuts the rest of the file short and must be rejected.
CUT_SHORT_SAMPLE = '''
#[cfg(test)]
mod broken {
    fn never_closes() {}

impl Controller {
    fn hidden_fault(&self) {
        let pb = self.playback.borrow();
        self.stop();
    }

    fn stop(&self) {
        self.playback.borrow_mut().playing = false;
    }
}
'''

# Mend A: external test files declared via `#[cfg(test)] mod x;` (including inside a skipped test
# module) are left out, real non-test submodules are still audited, and missing test files fail.
EXTERNAL_TEST_FILE_SKIPPED = {
    'src/app.rs': '''
impl Controller {
    fn stop(&self) {
        self.playback.borrow_mut().playing = false;
    }
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod nested {
    mod extra;
}
''',
    'src/app/tests.rs': '''
fn helper(ctl: &Controller) {
    let pb = ctl.playback.borrow();
    ctl.stop();
}
''',
    'src/app/nested/extra.rs': '''
fn extra_helper(ctl: &Controller) {
    let pb = ctl.playback.borrow();
    ctl.stop();
}
''',
}

EXTERNAL_APP_FILE_AUDITED = {
    'src/app.rs': '''
mod real;

impl Controller {
    fn stop(&self) {
        self.playback.borrow_mut().playing = false;
    }
}
''',
    'src/app/real.rs': '''
impl Controller {
    fn real_fault(&self) {
        let pb = self.playback.borrow();
        self.stop();
    }
}
''',
}

MISSING_TEST_FILE = {
    'src/app.rs': '''
#[cfg(test)]
mod missing_tests;
''',
}


def self_test():
    def check_files(files):
        with tempfile.TemporaryDirectory() as root:
            for rel, text in files.items():
                full = os.path.join(root, rel)
                os.makedirs(os.path.dirname(full), exist_ok=True)
                open(full, 'w', encoding='utf-8').write(text)
            source = Source(root)
            return source.audit(), source.cut_short

    def check(text):
        return check_files({'src/sample.rs': text})

    wanted = [
        (AS_IT_WAS, ['src/sample.rs:4: `settings` is held for reading by the head of this `match`, to its end: jam_control() writes it',
                     'src/sample.rs:4: `settings` is held for reading by the head of this `match`, to its end: set_volume() writes it']),
        (AS_MENDED, []),
        (OTHER_SHAPES, ['src/sample.rs:17: `playback` is borrowed for reading in a statement that also calls it: stop() writes it',
                        'src/sample.rs:25: `playback` is held for writing by the head of this `if let`, to its end: sync_transport() reads it',
                        'src/sample.rs:4: `playback` is held for reading as `pb`, to the end of its block: stop() writes it']),
        (TEST_FIELD_ABOVE, ['src/sample.rs:10: `playback` is held for reading as `pb`, to the end of its block: stop() writes it']),
        (TEST_MODULE_ABOVE, ['src/sample.rs:14: `playback` is held for reading as `pb`, to the end of its block: stop() writes it']),
        (TEST_OTHER_ITEMS_ABOVE, ['src/sample.rs:19: `playback` is held for reading as `pb`, to the end of its block: stop() writes it']),
        (SAVED_LATER, []),
        (CFG_NOT_TEST, ['src/sample.rs:5: `playback` is held for reading as `pb`, to the end of its block: stop() writes it']),
        (DIFFERENT_SUBCELLS, []),
        (SAME_SUBCELL, ['src/sample.rs:4: `guest.aims` is borrowed for writing in a statement that also calls it: peek_aims() reads it']),
        (ONE_LINE_IF_LET_SAFE, []),
        (ONE_LINE_IF_LET_FAULT, [
            'src/sample.rs:4: `playback` is held for reading by the head of this `if let`, to its end: stop() writes it',
            'src/sample.rs:8: `playback` is held for reading by the head of this `if let`, to its end: stop() writes it',
        ]),
        (HEAD_CALL_FAULT, ['src/sample.rs:4: `settings` is held for reading by the head of this `match`, to its end: decide() writes it']),
        (CONFIRM_ACTION_LATER, []),
        (CONFIRM_ACTION_SYNC_FAULT, ['src/sample.rs:4: `prompt` is held for reading as `prompt`, to the end of its block: confirm_action() writes it']),
    ]
    failed = False
    for text, expected in wanted:
        got, cut = check(text)
        if cut:
            failed = True
            print('borrow-audit: valid sample was cut short:', *cut, sep='\n  ')
        if got != sorted(expected):
            failed = True
            print('borrow-audit: the script did not report what it should have. Expected:', *sorted(expected), 'and got:', *got, sep='\n  ')
    for files, expected in [
        (EXTERNAL_TEST_FILE_SKIPPED, []),
        (EXTERNAL_APP_FILE_AUDITED, ['src/app/real.rs:4: `playback` is held for reading as `pb`, to the end of its block: stop() writes it']),
    ]:
        got, cut = check_files(files)
        if cut:
            failed = True
            print('borrow-audit: valid multi-file sample was cut short:', *cut, sep='\n  ')
        if got != sorted(expected):
            failed = True
            print('borrow-audit: multi-file sample did not match. Expected:', *sorted(expected), 'and got:', *got, sep='\n  ')
    for label, sample in [
        ('cut-short sample', {'src/sample.rs': CUT_SHORT_SAMPLE}),
        ('missing test module', MISSING_TEST_FILE),
    ]:
        _, cut = check_files(sample)
        if not cut:
            failed = True
            print(f'borrow-audit: {label} was not rejected')
    if not failed:
        print('borrow-audit: the script reports the fault 0.40.9 had, each of its three shapes, faults below #[cfg(test)] items, cut-short files, and nothing where there is none')
    return 1 if failed else 0


if __name__ == '__main__':
    if '--self-test' in sys.argv:
        sys.exit(self_test())
    root = next((arg for arg in sys.argv[1:] if not arg.startswith('-')), os.path.join(os.path.dirname(os.path.abspath(__file__)), '..'))
    source = Source(root)
    total_read = 0
    total_lines = 0
    for path, (read_lines, lines_in_file) in source.counts.items():
        total_read += read_lines
        total_lines += lines_in_file
        print(f'{path}: {read_lines}/{lines_in_file} lines read')
    print(f'borrow-audit: read {total_read}/{total_lines} app lines across {len(source.counts)} files')
    test_lines = 0
    for path, lines_in_file in source.test_counts.items():
        test_lines += lines_in_file
        print(f'{path}: skipped test file ({lines_in_file} lines)')
    print(f'borrow-audit: skipped {len(source.test_counts)} test files ({test_lines} lines)')
    if source.cut_short:
        for path, reason in source.cut_short:
            print(f'{path}: cut short ({reason})')
        print(f'borrow-audit: {len(source.cut_short)} file{"s" if len(source.cut_short) != 1 else ""} cut short while skipping #[cfg(test)] items')
        sys.exit(1)
    found = source.audit()
    for line in found:
        print(line)
    if found:
        print(f'borrow-audit: {len(found)} place{"s" if len(found) != 1 else ""} where a cell is borrowed twice at once (see the top of scripts/borrow-audit.py). End the first borrow before the call: read what is needed into a `let` of its own.')
        sys.exit(1)
    print('borrow-audit: no cell of the controller is borrowed twice at once, as far as this can see')
