//! The check of a parsed body: every path it reads is one the template's variables or the body's own names define,
//! wherever it stands, in a branch never taken and inside a filter's expression too.

use std::collections::HashMap;

use jsjson::JsStr;

use crate::parse::{Case, Conditional, Cycle, Loop, Node};
use crate::template::TemplateError;
use crate::tokenizer::{Argument, FilterCall, FilteredValue, Operand, Property, Step, SyntaxError};
use crate::value::Value;

/// A path nothing defines is an error of the render, as Symphony classes an unknown variable.
const UNDEFINED: TemplateError = TemplateError::Render;

/// What a value is, as far as the names it may be asked for depend on it.
#[derive(Clone, Copy)]
enum Shape {
    Text,
    Number,
    Boolean,
    List(&'static Shape),
    Object(&'static [(&'static str, Shape)]),
    /// Whatever a filter or an assignment gives: no property of it is known.
    Computed,
}

/// The variables a body may use: Symphony's `issue`, with every normalized field, and `attempt`, null on the first
/// round.
const VARIABLES: [(&str, Shape); 2] = [
    (
        "issue",
        Shape::Object(&[
            ("id", Shape::Text),
            ("identifier", Shape::Text),
            ("title", Shape::Text),
            ("description", Shape::Text),
            ("priority", Shape::Number),
            ("state", Shape::Text),
            ("branch_name", Shape::Text),
            ("url", Shape::Text),
            ("labels", Shape::List(&Shape::Text)),
            (
                "blocked_by",
                Shape::List(&Shape::Object(&[
                    ("id", Shape::Text),
                    ("identifier", Shape::Text),
                    ("state", Shape::Text),
                ])),
            ),
            ("created_at", Shape::Text),
            ("updated_at", Shape::Text),
        ]),
    ),
    ("attempt", Shape::Number),
];

/// What the body and the options of a kind of loop may read besides the variables around it.
struct LoopKind {
    /// The name of its record.
    record: &'static str,
    shape: Shape,
    /// Whether an option may be `continue`, where the last loop of the same name stopped.
    continues: bool,
}

const FOR: LoopKind = LoopKind { record: "forloop", shape: FOR_RECORD, continues: true };
const TABLE_ROW: LoopKind = LoopKind { record: "tablerowloop", shape: TABLE_ROW_RECORD, continues: false };

const FOR_RECORD: Shape = Shape::Object(&[
    ("index", Shape::Number),
    ("index0", Shape::Number),
    ("rindex", Shape::Number),
    ("rindex0", Shape::Number),
    ("length", Shape::Number),
    ("first", Shape::Boolean),
    ("last", Shape::Boolean),
    ("name", Shape::Text),
]);

const TABLE_ROW_RECORD: Shape = Shape::Object(&[
    ("index", Shape::Number),
    ("index0", Shape::Number),
    ("rindex", Shape::Number),
    ("rindex0", Shape::Number),
    ("length", Shape::Number),
    ("first", Shape::Boolean),
    ("last", Shape::Boolean),
    ("name", Shape::Text),
    ("row", Shape::Number),
    ("col", Shape::Number),
    ("col0", Shape::Number),
    ("col_first", Shape::Boolean),
    ("col_last", Shape::Boolean),
]);

impl Shape {
    /// What a name reads of the value: an object's own field, a list's size, first and last, a text's size.
    fn field(self, name: &JsStr) -> Option<Shape> {
        match (self, name.to_str()?) {
            (Shape::Object(fields), name) => {
                fields.iter().find(|(field, _)| *field == name).map(|(_, shape)| *shape)
            }
            (Shape::List(_) | Shape::Text, "size") => Some(Shape::Number),
            (Shape::List(element), "first" | "last") => Some(*element),
            _ => None,
        }
    }

    /// What each element a loop or an expression's filter takes from the value is.
    fn element(self) -> Shape {
        match self {
            Shape::List(element) => *element,
            Shape::Text => Shape::Text,
            _ => Shape::Computed,
        }
    }
}

/// Names and what their values are. None is a name that has a value only the way some nodes ran.
type Names<'t> = HashMap<&'t JsStr, Option<Shape>>;

/// The names visible at a place: its own, and those of the places around it.
#[derive(Clone, Copy)]
struct Scope<'a> {
    names: &'a Names<'a>,
    outer: Option<&'a Scope<'a>>,
}

impl<'a> Scope<'a> {
    fn within(names: &'a Names<'a>, outer: &'a Scope<'a>) -> Scope<'a> {
        Scope { names, outer: Some(outer) }
    }

    fn shape(&self, name: &JsStr) -> Option<Shape> {
        let mut scope = Some(self);
        while let Some(Scope { names, outer }) = scope {
            if let Some(Some(shape)) = names.get(name) {
                return Some(*shape);
            }
            scope = *outer;
        }
        None
    }
}

/// Checks a parsed body. A path that nothing defines is a render error; an unknown filter that the parser could not
/// refuse, or an expression in a filter's argument that does not parse, a parse error.
pub fn check(body: &[Node]) -> Result<(), TemplateError> {
    let variables = VARIABLES.iter().map(|(name, shape)| (JsStr::new(name), Some(*shape))).collect();
    check_nodes(body, &Scope { names: &variables, outer: None }).map(drop)
}

/// Checks nodes that run in order and answers the names they assign.
fn check_nodes<'t>(nodes: &'t [Node], outer: &Scope<'_>) -> Result<Names<'t>, TemplateError> {
    let mut sequence = Sequence { outer, names: Names::new() };
    for node in nodes {
        sequence.check(node)?;
    }
    Ok(sequence.names)
}

/// Nodes that run in order, checked up to one of them. Nested nodes are checked by recursion, so each method keeps to
/// one kind of node and its frame small.
struct Sequence<'a, 't> {
    outer: &'a Scope<'a>,
    /// The names the nodes so far assigned.
    names: Names<'t>,
}

impl<'t> Sequence<'_, 't> {
    fn scope(&self) -> Scope<'_> {
        Scope::within(&self.names, self.outer)
    }

    fn check(&mut self, node: &'t Node) -> Result<(), TemplateError> {
        match node {
            Node::Text(_) | Node::Nothing | Node::Break | Node::Continue => Ok(()),
            Node::Output(value) => check_value(value, &self.scope()),
            Node::Cycle(cycle) => check_cycle(cycle, &self.scope()),
            Node::Increment(name) | Node::Decrement(name) => self.define(name),
            Node::Assign { name, value } => check_value(value, &self.scope()).and_then(|()| self.define(name)),
            Node::Capture { name, body } => self.follow(body).and_then(|()| self.define(name)),
            Node::Liquid(body) => self.follow(body),
            Node::If(conditional) => self.conditional(conditional, conditional.otherwise.is_some()),
            Node::Unless(conditional) => self.conditional(conditional, false),
            Node::Case(case) => self.case(case),
            Node::For { each, body, otherwise } => self.each(each, body, otherwise),
            Node::TableRow { each, body } => self.table_row(each, body),
        }
    }

    fn define(&mut self, name: &'t JsStr) -> Result<(), TemplateError> {
        self.names.insert(name, Some(Shape::Computed));
        Ok(())
    }

    /// Checks nodes that run next, and adds their names.
    fn follow(&mut self, body: &'t [Node]) -> Result<(), TemplateError> {
        for (name, shape) in check_nodes(body, &self.scope())? {
            let known = self.names.entry(name).or_default();
            *known = shape.or(*known);
        }
        Ok(())
    }

    fn conditional(&mut self, conditional: &'t Conditional, exhaustive: bool) -> Result<(), TemplateError> {
        let names = check_branches(conditional, &self.scope())?;
        self.join(names, exhaustive);
        Ok(())
    }

    fn case(&mut self, case: &'t Case) -> Result<(), TemplateError> {
        let scope = self.scope();
        check_case_values(case, &scope)?;
        let mut names = Vec::new();
        for branch in &case.branches {
            names.push(check_nodes(&branch.body, &scope)?);
        }
        names.push(check_nodes(&case.otherwise, &scope)?);
        self.join(names, false);
        Ok(())
    }

    fn each(&mut self, each: &'t Loop, body: &'t [Node], otherwise: &'t [Node]) -> Result<(), TemplateError> {
        let scope = self.scope();
        let own = check_loop(&FOR, each, &scope)?;
        let names = vec![check_nodes(body, &Scope::within(&own, &scope))?, check_nodes(otherwise, &scope)?];
        self.join(names, false);
        Ok(())
    }

    fn table_row(&mut self, each: &'t Loop, body: &'t [Node]) -> Result<(), TemplateError> {
        let scope = self.scope();
        let own = check_loop(&TABLE_ROW, each, &scope)?;
        let names = check_nodes(body, &Scope::within(&own, &scope))?;
        self.join(vec![names], false);
        Ok(())
    }

    /// Adds the names of alternatives of which at most one ran, or, where they are `exhaustive`, exactly one. A name
    /// has a value after them when it had one before, or when every one of exhaustive alternatives gives it one.
    fn join(&mut self, alternatives: Vec<Names<'t>>, exhaustive: bool) {
        let mut certain: HashMap<&'t JsStr, usize> = HashMap::new();
        for (name, shape) in alternatives.iter().flatten() {
            *certain.entry(name).or_default() += usize::from(shape.is_some());
        }
        for (name, certain) in certain {
            let known = self.scope().shape(name).is_some();
            let defined = known || exhaustive && certain == alternatives.len();
            self.names.insert(name, defined.then_some(Shape::Computed));
        }
    }
}

/// Checks every condition before any body, and answers the names of each body.
fn check_branches<'t>(conditional: &'t Conditional, scope: &Scope<'_>) -> Result<Vec<Names<'t>>, TemplateError> {
    for branch in &conditional.branches {
        check_value(&branch.condition, scope)?;
    }
    let mut names = Vec::new();
    for body in conditional.branches.iter().map(|branch| &branch.body).chain(&conditional.otherwise) {
        names.push(check_nodes(body, scope)?);
    }
    Ok(names)
}

fn check_case_values(case: &Case, scope: &Scope<'_>) -> Result<(), TemplateError> {
    check_value(&case.value, scope)?;
    for value in case.branches.iter().flat_map(|branch| &branch.values) {
        shape_of(value, scope)?;
    }
    Ok(())
}

/// Checks what a loop goes over and its options, and answers the names it gives its body.
fn check_loop<'t>(kind: &LoopKind, each: &'t Loop, scope: &Scope<'_>) -> Result<Names<'t>, TemplateError> {
    let element = shape_of(&each.collection, scope)?.element();
    let options = Names::from([(JsStr::new("continue"), kind.continues.then_some(Shape::Number))]);
    for option in [&each.limit, &each.offset, &each.columns].into_iter().flatten() {
        shape_of(option, &Scope::within(&options, scope))?;
    }
    Ok(Names::from([(&*each.variable, Some(element)), (JsStr::new(kind.record), Some(kind.shape))]))
}

fn check_cycle(cycle: &Cycle, scope: &Scope<'_>) -> Result<(), TemplateError> {
    for candidate in &cycle.candidates {
        check_value(&candidate.value, scope)?;
    }
    cycle.group.as_ref().map_or(Ok(()), |group| shape_of(group, scope).map(drop))
}

fn check_value(value: &FilteredValue, scope: &Scope<'_>) -> Result<(), TemplateError> {
    let mut input = shape_of_expression(&value.expression, scope)?;
    for FilterCall { filter, arguments, nesting } in &value.filters {
        let rest = if filter.ok_or(SyntaxError)?.takes_expression() {
            check_expression_filter(arguments, *nesting, input.element(), scope)?
        } else {
            arguments
        };
        for argument in rest {
            if let Argument::Positional(value) | Argument::Keyword(_, Some(value)) = argument {
                shape_of(value, scope)?;
            }
        }
        input = Shape::Computed;
    }
    Ok(())
}

/// Checks the expression of a filter that evaluates one over each element, which its first argument names, and
/// answers its other arguments. Both must be written as quoted texts, or what they are is not known here.
fn check_expression_filter<'a>(
    arguments: &'a [Argument],
    nesting: usize,
    element: Shape,
    scope: &Scope<'_>,
) -> Result<&'a [Argument], TemplateError> {
    let [
        Argument::Positional(Operand::Constant(Value::Text(name))),
        Argument::Positional(Operand::Constant(Value::Text(expression))),
        rest @ ..,
    ] = arguments
    else {
        return Err(UNDEFINED);
    };
    let own = Names::from([(&***name, Some(element))]);
    check_value(&FilteredValue::parse(expression, nesting)?, &Scope::within(&own, scope))?;
    Ok(rest)
}

fn shape_of_expression(steps: &[Step], scope: &Scope<'_>) -> Result<Shape, TemplateError> {
    if let [Step::Operand(operand)] = steps {
        return shape_of(operand, scope);
    }
    for step in steps {
        if let Step::Operand(operand) = step {
            shape_of(operand, scope)?;
        }
    }
    Ok(Shape::Computed)
}

fn shape_of(operand: &Operand, scope: &Scope<'_>) -> Result<Shape, TemplateError> {
    match operand {
        Operand::Constant(Value::Number(_)) => Ok(Shape::Number),
        Operand::Constant(Value::Text(_)) => Ok(Shape::Text),
        Operand::Constant(_) => Ok(Shape::Computed),
        Operand::Range(ends) => {
            shape_of(&ends.0, scope)?;
            shape_of(&ends.1, scope)?;
            Ok(Shape::List(&Shape::Number))
        }
        Operand::Property(property) => shape_of_property(property, scope),
    }
}

fn shape_of_property(property: &Property, scope: &Scope<'_>) -> Result<Shape, TemplateError> {
    let (mut shape, keys) = match (&property.base, &property.keys[..]) {
        (Some(base), keys) => (shape_of(base, scope)?, keys),
        (None, [Operand::Constant(Value::Text(name)), keys @ ..]) => (scope.shape(name).ok_or(UNDEFINED)?, keys),
        _ => return Err(UNDEFINED),
    };
    for key in keys {
        let read = match (key, shape) {
            (Operand::Constant(Value::Text(name)), _) => shape.field(name),
            (Operand::Constant(Value::Number(index)), Shape::List(element)) if index.trunc() == *index => {
                index.is_finite().then_some(*element)
            }
            // An index that a number variable gives.
            (Operand::Property(index), _) => match (shape_of_property(index, scope)?, shape) {
                (Shape::Number, Shape::List(element)) => Some(*element),
                _ => None,
            },
            _ => None,
        };
        shape = read.ok_or(UNDEFINED)?;
    }
    Ok(shape)
}
