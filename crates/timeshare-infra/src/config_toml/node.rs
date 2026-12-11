//! A cursor over the merged config that knows its key path, so every error names its key.

use std::collections::BTreeMap;
use timeshare_app::ports::config::ConfigError;
use toml::{Table, Value};

use super::Res;
use super::checks::Checker;
use super::source::Cx;

/// A value in the merged config, with the key path that leads to it.
#[derive(Clone)]
pub(super) struct Node<'a> {
    cx: &'a Cx,
    pub(super) path: Vec<String>,
    pub(super) value: &'a Value,
}

/// A table node.
pub(super) struct Fields<'a> {
    node: Node<'a>,
    table: &'a Table,
}

impl<'a> Node<'a> {
    pub(super) fn root(cx: &'a Cx, value: &'a Value) -> Self {
        Node {
            cx,
            path: Vec::new(),
            value,
        }
    }

    pub(super) fn err(&self, message: impl Into<String>) -> ConfigError {
        self.cx.error(&self.path, message)
    }

    /// An error at another key path (a descendant of this node).
    pub(super) fn err_at(&self, path: &[String], message: impl Into<String>) -> ConfigError {
        self.cx.error(path, message)
    }

    pub(super) fn must_be(&self, what: &str) -> ConfigError {
        self.err(format!("must be {what}"))
    }

    pub(super) fn child(&self, key: &str, value: &'a Value) -> Self {
        let mut path = self.path.clone();
        path.push(key.to_owned());
        Node {
            cx: self.cx,
            path,
            value,
        }
    }

    pub(super) fn table(&self) -> Res<Fields<'a>> {
        let Value::Table(table) = self.value else {
            return Err(self.must_be("a table"));
        };
        Ok(Fields {
            node: self.clone(),
            table,
        })
    }

    pub(super) fn string(&self) -> Res<&'a str> {
        self.value.as_str().ok_or_else(|| self.must_be("a string"))
    }

    pub(super) fn boolean(&self) -> Res<bool> {
        self.value
            .as_bool()
            .ok_or_else(|| self.must_be("a boolean"))
    }

    pub(super) fn at_least(&self, min: i64) -> Res<u64> {
        let n = self
            .value
            .as_integer()
            .ok_or_else(|| self.must_be("an integer"))?;
        u64::try_from(n)
            .ok()
            .filter(|_| n >= min)
            .ok_or_else(|| self.err(format!("must be at least {min}")))
    }

    /// A count of at least 1.
    pub(super) fn count_u32(&self) -> Res<u32> {
        u32::try_from(self.at_least(1)?).map_err(|_| self.err("is too large"))
    }

    pub(super) fn port(&self) -> Res<u16> {
        let n = self
            .value
            .as_integer()
            .ok_or_else(|| self.must_be("an integer"))?;
        u16::try_from(n)
            .ok()
            .filter(|p| *p > 0)
            .ok_or_else(|| self.must_be("an integer from 1 to 65535"))
    }

    pub(super) fn start_order(&self) -> Res<u16> {
        let n = self
            .value
            .as_integer()
            .ok_or_else(|| self.must_be("an integer"))?;
        u16::try_from(n).map_err(|_| self.must_be("an integer from 0 to 65535"))
    }

    /// The elements of a list; element `i` has the key `<list>.i`.
    pub(super) fn items(&self, what: &str) -> Res<Vec<Self>> {
        let items = self.value.as_array().ok_or_else(|| self.must_be(what))?;
        Ok(items
            .iter()
            .enumerate()
            .map(|(i, v)| self.child(&i.to_string(), v))
            .collect())
    }

    pub(super) fn strings(&self) -> Res<Vec<String>> {
        self.items("a list of strings")?
            .iter()
            .map(|n| n.string().map(String::from))
            .collect()
    }

    /// A map of strings whose values are templates.
    pub(super) fn templates_map(&self, check: &Checker) -> Res<BTreeMap<String, String>> {
        let mut out = BTreeMap::new();
        for (key, node) in self.table()?.entries() {
            let text = node.string()?;
            check.run(text).map_err(|m| node.err(m))?;
            out.insert(key.clone(), text.to_owned());
        }
        Ok(out)
    }

    /// A list of strings that are templates.
    pub(super) fn templates_list(&self, check: &Checker) -> Res<Vec<String>> {
        let mut out = Vec::new();
        for node in self.items("a list of strings")? {
            let text = node.string()?;
            check.run(text).map_err(|m| node.err(m))?;
            out.push(text.to_owned());
        }
        Ok(out)
    }

    /// Checks every string below this node that contains a placeholder.
    pub(super) fn check_templates_in(&self, check: &Checker) -> Res<()> {
        match self.value {
            Value::String(text) if text.contains('{') => check.run(text).map_err(|m| self.err(m)),
            Value::Array(_) => self
                .items("a list")?
                .iter()
                .try_for_each(|n| n.check_templates_in(check)),
            Value::Table(_) => self
                .table()?
                .entries()
                .try_for_each(|(_, n)| n.check_templates_in(check)),
            Value::String(_)
            | Value::Integer(_)
            | Value::Float(_)
            | Value::Boolean(_)
            | Value::Datetime(_) => Ok(()),
        }
    }
}

impl<'a> Fields<'a> {
    pub(super) fn get(&self, key: &str) -> Option<Node<'a>> {
        self.table.get(key).map(|v| self.node.child(key, v))
    }

    pub(super) fn require(&self, key: &str) -> Res<Node<'a>> {
        self.get(key)
            .ok_or_else(|| self.node.err(format!("missing key '{key}'")))
    }

    pub(super) fn opt_string(&self, key: &str) -> Res<Option<String>> {
        self.get(key)
            .map(|n| n.string().map(String::from))
            .transpose()
    }

    pub(super) fn opt_bool(&self, key: &str) -> Res<Option<bool>> {
        self.get(key).map(|n| n.boolean()).transpose()
    }

    /// Fails on the first key that is not in `allowed`.
    pub(super) fn only(&self, allowed: &[&str]) -> Res<()> {
        match self
            .table
            .iter()
            .find(|(k, _)| !allowed.contains(&k.as_str()))
        {
            Some((key, value)) => Err(self
                .node
                .child(key, value)
                .err(format!("unknown key (valid keys: {})", allowed.join(", ")))),
            None => Ok(()),
        }
    }

    pub(super) fn entries(&self) -> impl Iterator<Item = (&'a String, Node<'a>)> + '_ {
        self.table.iter().map(|(k, v)| (k, self.node.child(k, v)))
    }
}
