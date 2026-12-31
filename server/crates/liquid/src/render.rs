//! Runs the nodes of a body.

use std::collections::HashMap;
use std::rc::Rc;

use jsjson::{JsStr, JsString};

use crate::evaluate::{Context, Environment, Scope};
use crate::limits::Limits;
use crate::parse::{Case, Conditional, Cycle, Loop, Node};
use crate::tokenizer::{FilteredValue, Operand};
use crate::units;
use crate::value::{LoopRecord, RenderError, Value, number_text, slice};

/// Renders a parsed body with its variables, by the caller's clock in milliseconds since the epoch.
pub fn render(
    body: &[Node],
    variables: HashMap<JsString, Value>,
    clock: &dyn Fn() -> i64,
) -> Result<JsString, RenderError> {
    let limits = Limits::new(clock);
    let mut renderer = Renderer {
        context: Context::new(Environment::Variables(variables), &limits),
        leaving: None,
        reached: HashMap::new(),
        turns: HashMap::new(),
    };
    let mut out = JsString::new();
    renderer.nodes(body, &mut out)?;
    Ok(units::whole(out))
}

/// The tag that ended the nodes being rendered; a `break` outweighs a `continue`.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Leave {
    Continue,
    Break,
}

struct Renderer<'r> {
    context: Context<'r>,
    /// Set until the next `for` goes on. Whoever renders nodes stops after the first while it is.
    leaving: Option<Leave>,
    /// The offset after the last element each `for` took, by the loop's name: what `offset: continue` reads.
    reached: HashMap<JsString, Value>,
    /// The next candidate of each `cycle`.
    turns: HashMap<JsString, usize>,
}

impl Renderer<'_> {
    fn nodes(&mut self, nodes: &[Node], out: &mut JsString) -> Result<(), RenderError> {
        self.context.limits.check_time()?;
        for node in nodes {
            self.context.limits.check_time()?;
            self.node(node, out)?;
            if self.leaving.is_some() {
                break;
            }
        }
        Ok(())
    }

    fn node(&mut self, node: &Node, out: &mut JsString) -> Result<(), RenderError> {
        match node {
            Node::Text(text) => return self.write(text, out),
            Node::Nothing => {}
            Node::Output(value) => return self.output(value, out),
            Node::Assign { name, value } => return self.assign(name, value),
            Node::Capture { name, body } => return self.capture(name, body),
            Node::Increment(name) => {
                let count = self.count(name, 1.0);
                return self.write(number_text(count), out);
            }
            Node::Decrement(name) => {
                let count = self.count(name, -1.0) - 1.0;
                return self.write(number_text(count), out);
            }
            Node::Cycle(cycle) => return self.cycle(cycle, out),
            Node::If(conditional) => {
                let body = self.branch(conditional, false)?;
                return self.nodes(body, out);
            }
            Node::Unless(conditional) => {
                let body = self.branch(conditional, true)?;
                return self.nodes(body, out);
            }
            Node::Case(case) => return self.case(case, out),
            Node::For { each, body, otherwise } => return self.each(each, body, otherwise, out),
            Node::TableRow { each, body } => return self.table_row(each, body, out),
            Node::Liquid(body) => return self.nodes(body, out),
            Node::Break => self.leaving = Some(Leave::Break),
            Node::Continue => self.leaving = self.leaving.max(Some(Leave::Continue)),
        }
        Ok(())
    }

    /// Writes a text, whose length is claimed.
    fn write(&self, text: impl AsRef<JsStr>, out: &mut JsString) -> Result<(), RenderError> {
        self.context.limits.claim_for_tag(text.as_ref().length())?;
        out.push_str(text);
        Ok(())
    }

    fn output(&mut self, value: &FilteredValue, out: &mut JsString) -> Result<(), RenderError> {
        let text = self.context.value(value)?.written();
        self.write(&**text, out)
    }

    fn assign(&mut self, name: &JsStr, value: &FilteredValue) -> Result<(), RenderError> {
        let value = self.context.value(value)?;
        self.context.assigned.insert(name.to_owned(), value);
        Ok(())
    }

    fn capture(&mut self, name: &JsStr, body: &[Node]) -> Result<(), RenderError> {
        let mut text = JsString::new();
        self.nodes(body, &mut text)?;
        self.context.assigned.insert(name.to_owned(), text.into());
        Ok(())
    }

    /// The body of the first branch whose condition holds, or of the `else`. The condition of an `unless` holds
    /// when its value does not.
    fn branch<'n>(&mut self, conditional: &'n Conditional, unless: bool) -> Result<&'n [Node], RenderError> {
        for (index, branch) in conditional.branches.iter().enumerate() {
            let negated = unless && index == 0;
            if self.context.value(&branch.condition)?.is_falsy() == negated {
                return Ok(&branch.body);
            }
        }
        Ok(conditional.otherwise.as_deref().unwrap_or_default())
    }

    /// Moves a counter, which a body keeps beside the template's variables, and answers what it was.
    fn count(&mut self, name: &JsStr, step: f64) -> f64 {
        let Environment::Variables(variables) = &mut self.context.environment else { return 0.0 };
        let before = match variables.get(name) {
            Some(Value::Number(count)) => *count,
            _ => 0.0,
        };
        variables.insert(name.to_owned(), (before + step).into());
        before
    }

    fn cycle(&mut self, cycle: &Cycle, out: &mut JsString) -> Result<(), RenderError> {
        let group = cycle.group.as_ref().map_or(Ok(Value::Undefined), |group| self.context.operand(group))?;
        // Tags of one group and the same candidates take turns together.
        let mut name = JsString::clone(&group.to_text());
        for (index, candidate) in cycle.candidates.iter().enumerate() {
            name.push_str(if index == 0 { ":" } else { "," });
            name.push_str(&candidate.text);
        }
        if !self.turns.contains_key(&name) {
            self.context.limits.claim_for_tag(name.length())?;
        }
        let turn = self.turns.entry(name).or_default();
        // Candidates that differ only in where they are parted share their turns too, so the turn may be past these.
        let candidate = cycle.candidates.get(*turn).ok_or(RenderError)?;
        *turn = (*turn + 1) % cycle.candidates.len();
        let value = self.context.value(&candidate.value)?.resolved();
        if value.is_truthy() { self.write(&**value.written(), out) } else { Ok(()) }
    }

    /// Renders every branch one of whose values the case's equals, or the `else` when there is none.
    fn case(&mut self, case: &Case, out: &mut JsString) -> Result<(), RenderError> {
        let value = self.context.value(&case.value)?.resolved();
        let mut matched = false;
        for branch in &case.branches {
            if self.matches(&value, &branch.values)? {
                matched = true;
                self.nodes(&branch.body, out)?;
            }
        }
        if matched { Ok(()) } else { self.nodes(&case.otherwise, out) }
    }

    fn matches(&self, value: &Value, candidates: &[Operand]) -> Result<bool, RenderError> {
        for candidate in candidates {
            if value.equals(&self.context.operand(candidate)?) {
                return Ok(true);
            }
        }
        Ok(false)
    }

    fn option(&self, option: &Option<Operand>) -> Result<Value, RenderError> {
        option.as_ref().map_or(Ok(Value::Undefined), |option| self.context.operand(option))
    }

    fn each(
        &mut self,
        each: &Loop,
        body: &[Node],
        otherwise: &[Node],
        out: &mut JsString,
    ) -> Result<(), RenderError> {
        let Some(elements) = self.elements(each)? else { return self.nodes(otherwise, out) };
        let record = LoopRecord::new(elements.len(), each.name.clone(), None)?;
        for element in elements {
            self.enter("forloop", &record, each, element);
            self.leaving = None;
            self.nodes(body, out)?;
            self.context.leave();
            if self.leaving == Some(Leave::Break) {
                break;
            }
            record.advance();
        }
        self.leaving = None;
        Ok(())
    }

    /// The elements a `for` goes over, None when what it is given has none.
    fn elements(&mut self, each: &Loop) -> Result<Option<Vec<Value>>, RenderError> {
        let entries = self.context.operand(&each.collection)?.entries()?;
        if entries.is_empty() {
            return Ok(None);
        }
        let reached = self.reached.get(&**each.name).cloned().unwrap_or_default().or(Value::object(Vec::new())?);
        self.context.enter(Scope::of([("continue".into(), reached)]));
        let (offset, limit) = (self.option(&each.offset)?, self.option(&each.limit)?);
        self.context.leave();
        let taken = slice(slice(&entries, &offset, &Value::Undefined), &Value::Undefined, &limit);
        self.context.limits.claim_for_tag(taken.len())?;
        let end = offset.or(0.0.into()).plus(&taken.len().into());
        self.reached.insert(JsString::clone(&each.name), end);
        let mut taken = taken.to_vec();
        if each.reversed {
            taken.reverse();
        }
        Ok(Some(taken))
    }

    /// Opens the scope of one element of a loop, with the loop's record under its name.
    fn enter(&mut self, name: &str, record: &Rc<LoopRecord>, each: &Loop, element: Value) {
        let record = Value::Loop(record.clone());
        self.context.enter(Scope::of([(name.into(), record), (each.variable.clone(), element)]));
    }

    /// Renders the cells of a table and the rows around them, but not the table itself.
    fn table_row(&mut self, each: &Loop, body: &[Node], out: &mut JsString) -> Result<(), RenderError> {
        let (elements, record) = self.cells(each)?;
        for element in elements {
            self.write(cell_opening(&record), out)?;
            self.enter("tablerowloop", &record, each, element);
            self.nodes(body, out)?;
            self.context.leave();
            self.write("</td>", out)?;
            record.advance();
        }
        if record.length > 0.0 {
            out.push_str("</tr>");
        }
        Ok(())
    }

    /// The elements of a `tablerow`, and the record of its loop.
    fn cells(&self, each: &Loop) -> Result<(Vec<Value>, Rc<LoopRecord>), RenderError> {
        let entries = self.context.operand(&each.collection)?.entries()?;
        let offset = self.option(&each.offset)?.or(0.0.into());
        let limit = match self.option(&each.limit)? {
            Value::Undefined => entries.len().into(),
            limit => limit,
        };
        let taken = slice(&entries, &offset, &offset.plus(&limit)).to_vec();
        self.context.limits.claim_for_tag(taken.len())?;
        let columns = self.option(&each.columns)?.or(taken.len().into());
        let record = LoopRecord::new(taken.len(), each.name.clone(), Some(columns))?;
        Ok((taken, record))
    }
}

/// What opens the cell of an element, and a new row before the first cell of one.
fn cell_opening(record: &LoopRecord) -> String {
    let cell = format!("<td class=\"col{}\">", number_text(record.column() + 1.0));
    if record.column() != 0.0 {
        return cell;
    }
    let ended = if record.row() == 1.0 { "" } else { "</tr>" };
    format!("{ended}<tr class=\"row{}\">{cell}", number_text(record.row()))
}
