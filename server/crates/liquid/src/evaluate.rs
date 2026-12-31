//! What the expressions of a body evaluate to, in the scopes they stand in.

use std::collections::HashMap;

use jsjson::{JsStr, JsString};

use crate::limits::Limits;
use crate::tokenizer::{Argument, FilterCall, FilteredValue, Operand, Operator, Property, Step};
use crate::units;
use crate::value::{RenderError, Value, is_inherited};

/// The names an expression may use.
pub struct Context<'r> {
    pub limits: &'r Limits<'r>,
    /// The scopes of the loops and expression filters being evaluated, the innermost last.
    scopes: Vec<Scope>,
    /// The names the body assigned.
    pub assigned: HashMap<JsString, Value>,
    pub environment: Environment,
    /// How deep the filter being applied stands in the body.
    pub nesting: usize,
}

/// What a name is read from that no scope has.
pub enum Environment {
    /// The template's variables, and the counters a body keeps beside them.
    Variables(HashMap<JsString, Value>),
    /// The element whose members a filter reads by a path.
    Element(Value),
}

pub struct Scope {
    names: HashMap<JsString, Value>,
    /// Whether the scope also has the members every object inherits, which read as undefined from it.
    inherits: bool,
}

impl Scope {
    pub fn of<const N: usize>(names: [(JsString, Value); N]) -> Scope {
        Scope { names: HashMap::from(names), inherits: false }
    }

    fn read(&self, name: &JsStr) -> Option<Value> {
        let inherited = || (self.inherits && is_inherited(name)).then_some(Value::Undefined);
        self.names.get(name).cloned().or_else(inherited)
    }
}

impl<'r> Context<'r> {
    pub fn new(environment: Environment, limits: &'r Limits<'r>) -> Context<'r> {
        Context { limits, scopes: Vec::new(), assigned: HashMap::new(), environment, nesting: 0 }
    }

    /// Opens a scope. An error leaves it open: it ends the render.
    pub fn enter(&mut self, scope: Scope) {
        self.scopes.push(scope);
    }

    pub fn leave(&mut self) {
        self.scopes.pop();
    }

    /// Evaluates a filter's expression with the element under its name.
    pub fn over_element(
        &mut self,
        name: &JsStr,
        element: Value,
        expression: &FilteredValue,
    ) -> Result<Value, RenderError> {
        self.enter(Scope { inherits: true, ..Scope::of([(name.to_owned(), element)]) });
        let value = self.value(expression)?;
        self.leave();
        Ok(value)
    }

    /// Evaluates an expression and puts the value through its filters.
    pub fn value(&mut self, value: &FilteredValue) -> Result<Value, RenderError> {
        let mut result = self.expression(&value.expression)?;
        for FilterCall { filter, arguments, nesting } in &value.filters {
            let arguments: Vec<Value> =
                arguments.iter().map(|argument| self.argument(argument)).collect::<Result<_, _>>()?;
            self.nesting = *nesting;
            self.limits.check_time()?;
            result = filter.ok_or(RenderError)?.apply(self, result, &arguments)?;
        }
        Ok(result)
    }

    /// A keyword reaches its filter as a list of itself and its value.
    fn argument(&self, argument: &Argument) -> Result<Value, RenderError> {
        match argument {
            Argument::Positional(value) => self.operand(value),
            Argument::Keyword(name, value) => {
                let value = value.as_ref().map_or(Ok(Value::Undefined), |value| self.operand(value))?;
                Value::array(vec![name.clone().into(), value])
            }
        }
    }

    /// Computes the steps of an expression. An operand that is missing is undefined, and one that no operator takes
    /// hides those after it.
    fn expression(&self, steps: &[Step]) -> Result<Value, RenderError> {
        let mut operands: Vec<Value> = Vec::new();
        for step in steps {
            let result = match step {
                Step::Operand(operand) => self.operand(operand)?,
                Step::Operator(Operator::Not) => operands.pop().unwrap_or_default().is_falsy().into(),
                Step::Operator(operator) => {
                    let right = operands.pop().unwrap_or_default();
                    let left = operands.pop().unwrap_or_default();
                    holds(*operator, &left, &right).into()
                }
            };
            operands.push(result);
        }
        Ok(operands.into_iter().next().unwrap_or_default())
    }

    pub fn operand(&self, operand: &Operand) -> Result<Value, RenderError> {
        self.limits.check_time()?;
        match operand {
            Operand::Constant(value) => Ok(value.clone()),
            Operand::Property(property) => self.property(property),
            Operand::Range(ends) => {
                let low = self.operand(&ends.0)?.to_number();
                let high = self.operand(&ends.1)?.to_number();
                self.range(low, high)
            }
        }
    }

    fn range(&self, low: f64, high: f64) -> Result<Value, RenderError> {
        let count = high - low + 1.0;
        self.limits.claim_number(count)?;
        let mut numbers = Vec::with_capacity(count as usize);
        let mut number = low;
        while number < high + 1.0 {
            numbers.push(number.into());
            if number + 1.0 == number {
                // So far from 0 no next number would ever come.
                return Err(RenderError);
            }
            number += 1.0;
        }
        Value::array(numbers)
    }

    pub fn property(&self, property: &Property) -> Result<Value, RenderError> {
        let mut keys = Vec::with_capacity(property.keys.len());
        for key in &property.keys {
            keys.push(self.operand(key)?.resolved());
        }
        if let Some(base) = &property.base {
            return self.operand(base)?.path(&keys);
        }
        match keys.split_first() {
            Some((name, path)) => self.variable(name)?.path(path),
            None => Ok(Value::Undefined),
        }
    }

    /// Reads a name from the innermost scope that has it.
    fn variable(&self, key: &Value) -> Result<Value, RenderError> {
        let name = &**key.to_text();
        let scoped = self.scopes.iter().rev().find_map(|scope| scope.read(name));
        if let Some(value) = scoped.or_else(|| self.assigned.get(name).cloned()) {
            return Ok(value);
        }
        let given = match &self.environment {
            Environment::Variables(variables) => variables.get(name).cloned().map(Ok),
            Environment::Element(element) => element.member(name),
        };
        // The engine reads what nothing has from an object without members, whose size it knows.
        given.unwrap_or_else(|| Ok(if key.is_text("size") { 0.0.into() } else { Value::Undefined }))
    }
}

/// Whether two values are as an operator says.
fn holds(operator: Operator, left: &Value, right: &Value) -> bool {
    let ordered = || ![left, right].iter().any(|side| matches!(side, Value::Nil | Value::Empty | Value::Blank));
    match operator {
        Operator::Equal => left.equals(right),
        Operator::NotEqual => !left.equals(right),
        Operator::Greater => ordered() && left.is_greater(right),
        Operator::Less => ordered() && left.is_less(right),
        Operator::GreaterOrEqual => ordered() && left.is_at_least(right),
        Operator::LessOrEqual => ordered() && left.is_at_most(right),
        Operator::Contains => contains(left, right),
        Operator::And => !left.is_falsy() && !right.is_falsy(),
        Operator::Or => !left.is_falsy() || !right.is_falsy(),
        Operator::Not => right.is_falsy(),
    }
}

fn contains(holder: &Value, value: &Value) -> bool {
    // The text of a loop's record is made once, not for each element.
    let value = &if matches!(value, Value::Loop(_)) { value.resolved() } else { value.clone() };
    match holder.resolved() {
        Value::Array(array) => array.items.iter().any(|item| item.equals(value)),
        Value::Text(text) => units::find(&text.to_utf16(), &value.resolved().to_text().to_utf16()).is_some(),
        _ => false,
    }
}
