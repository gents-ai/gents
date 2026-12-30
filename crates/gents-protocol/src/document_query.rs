//! Typed GraphQL documents over the generated schema fields.
//!
//! Every value travels as a GraphQL variable, so callers never escape or
//! interpolate, and a field can only be compared with or assigned a value of
//! its declared kind. Rendering is pure; the store layer executes the result.

use std::borrow::Cow;
use std::fmt::Write as _;
use std::marker::PhantomData;

pub use gents_schemas::{fields, kind, Collection, Field};

use gents_schemas::kind::Kind;
use serde_json::{Map, Value};

/// A rendered operation: the document text and the variables it declares.
#[derive(Debug, Clone, PartialEq)]
pub struct Rendered {
    pub document: String,
    pub variables: Value,
}

/// A Rust value accepted where a field of kind `K` is compared or assigned.
pub trait Scalar<K> {
    fn into_json(self) -> Value;
}

macro_rules! string_scalar {
    ($($kind:ident),*) => {
        $(
            impl Scalar<kind::$kind> for &str {
                fn into_json(self) -> Value {
                    Value::String(self.to_owned())
                }
            }
            impl Scalar<kind::$kind> for &String {
                fn into_json(self) -> Value {
                    Value::String(self.clone())
                }
            }
            impl Scalar<kind::$kind> for String {
                fn into_json(self) -> Value {
                    Value::String(self)
                }
            }
        )*
    };
}

string_scalar!(Str, DateTime, DocId);

macro_rules! integer_scalar {
    ($($ty:ty),*) => {
        $(
            impl Scalar<kind::Int> for $ty {
                fn into_json(self) -> Value {
                    Value::from(self)
                }
            }
        )*
    };
}

integer_scalar!(i32, i64, u32, u64, usize);

impl Scalar<kind::Bool> for bool {
    fn into_json(self) -> Value {
        Value::Bool(self)
    }
}

impl Scalar<kind::Float> for f64 {
    fn into_json(self) -> Value {
        Value::from(self)
    }
}

impl Scalar<kind::Json> for Value {
    fn into_json(self) -> Value {
        self
    }
}

impl Scalar<kind::Json> for &Value {
    fn into_json(self) -> Value {
        self.clone()
    }
}

impl Scalar<kind::Float32List> for Vec<f32> {
    fn into_json(self) -> Value {
        Value::Array(
            self.into_iter()
                .map(|value| Value::from(f64::from(value)))
                .collect(),
        )
    }
}

impl Scalar<kind::Float32List> for &[f32] {
    fn into_json(self) -> Value {
        Value::Array(
            self.iter()
                .map(|value| Value::from(f64::from(*value)))
                .collect(),
        )
    }
}

/// Kinds DefraDB's filter input types give range operators. `ID` (`_docID`
/// and relation IDs) has equality and membership only.
pub trait Ordered {}
impl Ordered for kind::Str {}
impl Ordered for kind::Int {}
impl Ordered for kind::Float {}
impl Ordered for kind::DateTime {}

#[derive(Debug, Clone, PartialEq)]
enum Expr {
    Compare {
        field: &'static str,
        operator: &'static str,
        variable_type: Cow<'static, str>,
        value: Value,
    },
    Null {
        field: &'static str,
        operator: &'static str,
    },
    Contains {
        field: &'static str,
        value: Value,
    },
    Nested {
        field: &'static str,
        inner: Box<Expr>,
    },
    Group {
        operator: &'static str,
        members: Vec<Expr>,
    },
    Not(Box<Expr>),
}

impl Expr {
    fn compare(
        field: &'static str,
        operator: &'static str,
        variable_type: &'static str,
        value: Value,
    ) -> Self {
        Self::Compare {
            field,
            operator,
            variable_type: Cow::Borrowed(variable_type),
            value,
        }
    }

    #[inline(never)]
    fn json_compare(
        field: &'static str,
        path: &'static [&'static str],
        operator: &'static str,
        variable_type: &'static str,
        value: Value,
    ) -> Self {
        for name in path {
            crate::graphql::validate_graphql_name(name)
                .expect("JSON path keys are declared GraphQL names");
        }
        let (leaf, parents) = path.split_last().expect("JSON path has a leaf");
        let mut expr = Self::Compare {
            field: leaf,
            operator,
            variable_type: Cow::Borrowed(variable_type),
            value,
        };
        for parent in parents.iter().rev() {
            expr = Self::Nested {
                field: parent,
                inner: Box::new(expr),
            };
        }
        Self::Nested {
            field,
            inner: Box::new(expr),
        }
    }

    fn null(field: &'static str, operator: &'static str) -> Self {
        Self::Null { field, operator }
    }

    fn contains(field: &'static str, value: Value) -> Self {
        Self::Contains { field, value }
    }

    #[inline(never)]
    fn any_of(field: &'static str, variable_type: &'static str, mut values: Vec<Value>) -> Self {
        /* one value is compared with `_eq`: the store answers `_eq` on a
        document id by direct lookup but scans the whole collection for `_in`,
        even with a single value */
        if values.len() == 1 {
            return Self::Compare {
                field,
                operator: "_eq",
                variable_type: Cow::Borrowed(variable_type),
                value: values.remove(0),
            };
        }
        Self::Compare {
            field,
            operator: "_in",
            variable_type: Cow::Owned(format!("[{variable_type}!]")),
            value: Value::Array(values),
        }
    }

    #[inline(never)]
    fn none_of(field: &'static str, variable_type: &'static str, values: Vec<Value>) -> Self {
        Self::Compare {
            field,
            operator: "_nin",
            variable_type: Cow::Owned(format!("[{variable_type}!]")),
            value: Value::Array(values),
        }
    }

    fn group(operator: &'static str, members: Vec<Expr>) -> Self {
        Self::Group { operator, members }
    }

    #[inline(never)]
    fn and(self, other: Expr) -> Self {
        match self {
            Self::Group {
                operator: "_and",
                mut members,
            } => {
                members.push(other);
                Self::Group {
                    operator: "_and",
                    members,
                }
            }
            expr => Self::Group {
                operator: "_and",
                members: vec![expr, other],
            },
        }
    }

    fn and_opt(existing: Option<Expr>, other: Expr) -> Self {
        match existing {
            Some(existing) => existing.and(other),
            None => other,
        }
    }

    fn negate(self) -> Self {
        Self::Not(Box::new(self))
    }

    /// The field this one condition is on; a group or a negation is on none.
    fn field(&self) -> Option<&'static str> {
        match self {
            Self::Compare { field, .. }
            | Self::Null { field, .. }
            | Self::Contains { field, .. }
            | Self::Nested { field, .. } => Some(field),
            Self::Group { .. } | Self::Not(_) => None,
        }
    }

    /// The related document or JSON value this one condition is on.
    fn nested(&self) -> Option<&'static str> {
        match self {
            Self::Nested { field, .. } => Some(field),
            _ => None,
        }
    }

    #[inline(never)]
    fn session_scope(
        node_field: &'static str,
        session_field: &'static str,
        requester_field: &'static str,
        filed_under: Option<&'static str>,
        node_did: &str,
        session_id: &str,
        requester_did: Option<&str>,
    ) -> Self {
        let requester = match requester_did {
            Some(did) => Self::compare(
                requester_field,
                "_eq",
                kind::Str::GRAPHQL,
                Value::String(did.to_owned()),
            ),
            None => Self::null(requester_field, "_eq"),
        };
        let mut members = vec![
            Self::compare(
                node_field,
                "_eq",
                kind::Str::GRAPHQL,
                Value::String(node_did.to_owned()),
            ),
            Self::compare(
                session_field,
                "_eq",
                kind::Str::GRAPHQL,
                Value::String(session_id.to_owned()),
            ),
            requester,
        ];
        members.extend(filed_under.map(|field| Self::filed_under(field, node_did, session_id)));
        Self::Group {
            operator: "_and",
            members,
        }
    }

    fn filed_under(field: &'static str, node_did: &str, session_id: &str) -> Self {
        use gents_schemas::fields::agent_session as session;
        let equals = |name, value: &str| {
            Self::compare(
                name,
                "_eq",
                kind::Str::GRAPHQL,
                Value::String(value.to_owned()),
            )
        };
        Self::Nested {
            field,
            inner: Box::new(Self::Group {
                operator: "_and",
                members: vec![
                    equals(session::NODE_DID.name(), node_did),
                    equals(session::SESSION_ID.name(), session_id),
                ],
            }),
        }
    }
}

pub struct JsonPath<C, K> {
    field: Field<C, kind::Json>,
    path: &'static [&'static str],
    kind: PhantomData<fn() -> K>,
}

impl<C, K> JsonPath<C, K> {
    pub const fn new(field: Field<C, kind::Json>, path: &'static [&'static str]) -> Self {
        assert!(!path.is_empty(), "JSON path must have a leaf");
        Self {
            field,
            path,
            kind: PhantomData,
        }
    }
}

impl<C, K> Clone for JsonPath<C, K> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<C, K> Copy for JsonPath<C, K> {}

/// A filter over collection `C`.
#[derive(Debug, Clone, PartialEq)]
pub struct Filter<C> {
    expr: Expr,
    collection: PhantomData<fn() -> C>,
}

impl<C> Filter<C> {
    #[inline(always)]
    fn wrap(expr: Expr) -> Self {
        Self {
            expr,
            collection: PhantomData,
        }
    }

    #[inline(always)]
    pub fn eq<K, V>(field: Field<C, K>, value: V) -> Self
    where
        K: Kind,
        V: Scalar<K>,
    {
        Self::wrap(Expr::compare(
            field.name(),
            "_eq",
            K::GRAPHQL,
            value.into_json(),
        ))
    }

    #[inline(always)]
    pub fn json_eq<K, V>(path: JsonPath<C, K>, value: V) -> Self
    where
        K: Kind,
        V: Scalar<K>,
    {
        Self::wrap(Expr::json_compare(
            path.field.name(),
            path.path,
            "_eq",
            K::GRAPHQL,
            value.into_json(),
        ))
    }

    #[inline(always)]
    pub fn json_like<V>(path: JsonPath<C, kind::Str>, pattern: V) -> Self
    where
        V: Scalar<kind::Str>,
    {
        Self::wrap(Expr::json_compare(
            path.field.name(),
            path.path,
            "_like",
            kind::Str::GRAPHQL,
            pattern.into_json(),
        ))
    }

    #[inline(always)]
    pub fn ne<K, V>(field: Field<C, K>, value: V) -> Self
    where
        K: Kind,
        V: Scalar<K>,
    {
        Self::wrap(Expr::compare(
            field.name(),
            "_ne",
            K::GRAPHQL,
            value.into_json(),
        ))
    }

    #[inline(always)]
    pub fn gt<K, V>(field: Field<C, K>, value: V) -> Self
    where
        K: Kind + Ordered,
        V: Scalar<K>,
    {
        Self::wrap(Expr::compare(
            field.name(),
            "_gt",
            K::GRAPHQL,
            value.into_json(),
        ))
    }

    #[inline(always)]
    pub fn ge<K, V>(field: Field<C, K>, value: V) -> Self
    where
        K: Kind + Ordered,
        V: Scalar<K>,
    {
        Self::wrap(Expr::compare(
            field.name(),
            "_ge",
            K::GRAPHQL,
            value.into_json(),
        ))
    }

    #[inline(always)]
    pub fn lt<K, V>(field: Field<C, K>, value: V) -> Self
    where
        K: Kind + Ordered,
        V: Scalar<K>,
    {
        Self::wrap(Expr::compare(
            field.name(),
            "_lt",
            K::GRAPHQL,
            value.into_json(),
        ))
    }

    #[inline(always)]
    pub fn le<K, V>(field: Field<C, K>, value: V) -> Self
    where
        K: Kind + Ordered,
        V: Scalar<K>,
    {
        Self::wrap(Expr::compare(
            field.name(),
            "_le",
            K::GRAPHQL,
            value.into_json(),
        ))
    }

    #[inline(always)]
    pub fn like<V>(field: Field<C, kind::Str>, pattern: V) -> Self
    where
        V: Scalar<kind::Str>,
    {
        Self::wrap(Expr::compare(
            field.name(),
            "_like",
            kind::Str::GRAPHQL,
            pattern.into_json(),
        ))
    }

    #[inline(always)]
    pub fn is_null<K>(field: Field<C, K>) -> Self {
        Self::wrap(Expr::null(field.name(), "_eq"))
    }

    #[inline(always)]
    pub fn not_null<K>(field: Field<C, K>) -> Self {
        Self::wrap(Expr::null(field.name(), "_ne"))
    }

    #[inline(always)]
    pub fn contains<V>(field: Field<C, kind::StrList>, value: V) -> Self
    where
        V: Scalar<kind::Str>,
    {
        Self::wrap(Expr::contains(field.name(), value.into_json()))
    }

    /// Matches when the field equals any of `values`. An empty set matches no
    /// document, which DefraDB evaluates the same way.
    pub fn any_of<K, V, I>(field: Field<C, K>, values: I) -> Self
    where
        K: Kind,
        V: Scalar<K>,
        I: IntoIterator<Item = V>,
    {
        Self::wrap(Expr::any_of(
            field.name(),
            K::GRAPHQL,
            values.into_iter().map(Scalar::into_json).collect(),
        ))
    }

    pub fn none_of<K, V, I>(field: Field<C, K>, values: I) -> Self
    where
        K: Kind,
        V: Scalar<K>,
        I: IntoIterator<Item = V>,
    {
        Self::wrap(Expr::none_of(
            field.name(),
            K::GRAPHQL,
            values.into_iter().map(Scalar::into_json).collect(),
        ))
    }

    pub fn all<I>(filters: I) -> Self
    where
        I: IntoIterator<Item = Filter<C>>,
    {
        Self::wrap(Expr::group(
            "_and",
            filters.into_iter().map(|filter| filter.expr).collect(),
        ))
    }

    pub fn any<I>(filters: I) -> Self
    where
        I: IntoIterator<Item = Filter<C>>,
    {
        Self::wrap(Expr::group(
            "_or",
            filters.into_iter().map(|filter| filter.expr).collect(),
        ))
    }

    #[inline(always)]
    pub fn and(self, other: Filter<C>) -> Self {
        Self::wrap(self.expr.and(other.expr))
    }

    #[inline(always)]
    pub fn negate(self) -> Self {
        Self::wrap(self.expr.negate())
    }
}

/// The filter every session-owned collection shares: its node, session and
/// requester. A null requester matches documents written without one. A row
/// counts only when the session it is filed under is that session, where its
/// collection records one.
#[inline(always)]
pub fn session_scope<C>(node_did: &str, session_id: &str, requester_did: Option<&str>) -> Filter<C>
where
    C: gents_schemas::SessionScoped,
{
    Filter::wrap(Expr::session_scope(
        C::NODE_DID.name(),
        C::SESSION_ID.name(),
        C::REQUESTER_DID.name(),
        C::FILED_UNDER,
        node_did,
        session_id,
        requester_did,
    ))
}

/// Rows filed under one session, whoever requested them.
#[inline(always)]
pub fn filed_under_session<C>(node_did: &str, session_id: &str) -> Filter<C>
where
    C: gents_schemas::FiledUnderSession,
{
    Filter::wrap(Expr::filed_under("filed_under", node_did, session_id))
}

/// [`filed_under_session`] for a reader who names no node.
pub fn filed_under_session_id<C>(session_id: &str) -> Filter<C>
where
    C: gents_schemas::FiledUnderSession,
{
    Filter::wrap(Expr::Nested {
        field: "filed_under",
        inner: Box::new(Expr::compare(
            gents_schemas::fields::agent_session::SESSION_ID.name(),
            "_eq",
            kind::Str::GRAPHQL,
            Value::String(session_id.to_owned()),
        )),
    })
}

/// Rows filed under any of one node's sessions.
pub fn filed_under_sessions<C, V, I>(node_did: &str, session_ids: I) -> Filter<C>
where
    C: gents_schemas::FiledUnderSession,
    V: Scalar<kind::Str>,
    I: IntoIterator<Item = V>,
{
    use gents_schemas::fields::agent_session as session;
    Filter::wrap(Expr::Nested {
        field: "filed_under",
        inner: Box::new(Expr::Group {
            operator: "_and",
            members: vec![
                Expr::compare(
                    session::NODE_DID.name(),
                    "_eq",
                    kind::Str::GRAPHQL,
                    Value::String(node_did.to_owned()),
                ),
                Expr::any_of(
                    session::SESSION_ID.name(),
                    kind::Str::GRAPHQL,
                    session_ids.into_iter().map(Scalar::into_json).collect(),
                ),
            ],
        }),
    })
}

/// Answers whose parent `Question` belongs to `node_did`, narrowed to
/// `addressee_did` when given.
pub fn answer_for_question(
    node_did: &str,
    addressee_did: Option<&str>,
) -> Filter<gents_schemas::fields::question_answer::Doc> {
    use gents_schemas::fields::question as q;
    let mut members = vec![Expr::compare(
        q::NODE_DID.name(),
        "_eq",
        kind::Str::GRAPHQL,
        Value::String(node_did.to_owned()),
    )];
    if let Some(did) = addressee_did {
        members.push(Expr::compare(
            q::ADDRESSEE_DID.name(),
            "_eq",
            kind::Str::GRAPHQL,
            Value::String(did.to_owned()),
        ));
    }
    Filter::wrap(Expr::Nested {
        field: "question",
        inner: Box::new(if members.len() == 1 {
            members.remove(0)
        } else {
            Expr::Group {
                operator: "_and",
                members,
            }
        }),
    })
}

/// Variables accumulated while rendering one document.
#[derive(Debug, Default)]
struct Variables {
    declarations: Vec<String>,
    values: Map<String, Value>,
}

impl Variables {
    fn bind(&mut self, variable_type: &str, value: Value) -> String {
        let name = format!("v{}", self.declarations.len());
        self.declarations.push(format!("${name}: {variable_type}"));
        self.values.insert(name.clone(), value);
        format!("${name}")
    }

    fn bind_doc_id(&mut self, doc_id: &str) -> String {
        self.bind("[ID!]", Value::Array(vec![Value::from(doc_id)]))
    }

    fn header(&self) -> String {
        if self.declarations.is_empty() {
            String::new()
        } else {
            format!("({})", self.declarations.join(", "))
        }
    }
}

fn render_expr(expr: &Expr, variables: &mut Variables, out: &mut String) {
    match expr {
        Expr::Compare {
            field,
            operator,
            variable_type,
            value,
        } => {
            let reference = variables.bind(variable_type, value.clone());
            write!(out, "{field}: {{{operator}: {reference}}}").expect("write to string");
        }
        Expr::Null { field, operator } => {
            write!(out, "{field}: {{{operator}: null}}").expect("write to string");
        }
        Expr::Contains { field, value } => {
            let reference = variables.bind("String", value.clone());
            write!(out, "{field}: {{_any: {{_eq: {reference}}}}}").expect("write to string");
        }
        Expr::Nested { field, inner } => {
            write!(out, "{field}: {{").expect("write to string");
            render_expr(inner, variables, out);
            out.push('}');
        }
        Expr::Group {
            operator: "_and",
            members,
        } => {
            let mut required = Vec::with_capacity(members.len());
            conjuncts(members, &mut required);
            let merged = merge_nested(&required);
            let required: Vec<&Expr> = merged.iter().map(Cow::as_ref).collect();
            let (siblings, grouped) = if distinct_leaves(&required) {
                (required, Vec::new())
            } else {
                let fields: Vec<_> = required.iter().filter_map(|expr| expr.nested()).collect();
                required.into_iter().partition(|expr| {
                    let named = expr.nested();
                    named.is_some()
                        && fields.iter().filter(|field| Some(**field) == named).count() == 1
                })
            };
            for (index, member) in siblings.iter().enumerate() {
                if index > 0 {
                    out.push_str(", ");
                }
                render_expr(member, variables, out);
            }
            if grouped.is_empty() && !siblings.is_empty() {
                return;
            }
            if !siblings.is_empty() {
                out.push_str(", ");
            }
            render_group("_and", grouped.into_iter(), variables, out);
        }
        Expr::Group { operator, members } => {
            render_group(operator, members.iter(), variables, out);
        }
        Expr::Not(inner) => {
            out.push_str("_not: {");
            render_expr(inner, variables, out);
            out.push('}');
        }
    }
}

fn render_group<'a, I>(operator: &str, members: I, variables: &mut Variables, out: &mut String)
where
    I: Iterator<Item = &'a Expr>,
{
    write!(out, "{operator}: [").expect("write to string");
    for (index, member) in members.enumerate() {
        if index > 0 {
            out.push_str(", ");
        }
        out.push('{');
        render_expr(member, variables, out);
        out.push('}');
    }
    out.push(']');
}

/// The conditions that must all hold, each once.
fn conjuncts<'a>(members: &'a [Expr], required: &mut Vec<&'a Expr>) {
    for member in members {
        match member {
            Expr::Group {
                operator: "_and",
                members,
            } if !members.is_empty() => conjuncts(members, required),
            expr if required.contains(&expr) => {}
            expr => required.push(expr),
        }
    }
}

/// The conditions, with those on one related document or JSON value under
/// different keys made one. DefraDB takes a condition on a JSON value inside
/// `_and` for one on a related document, and then joins the filed session
/// without its filter, reading every `AgentSession`.
fn merge_nested<'a>(required: &[&'a Expr]) -> Vec<Cow<'a, Expr>> {
    let mut merged: Vec<Cow<'a, Expr>> = Vec::with_capacity(required.len());
    'required: for &expr in required {
        if let Expr::Nested { field, inner } = expr {
            for held in &mut merged {
                let Expr::Nested {
                    field: held_field,
                    inner: held_inner,
                } = held.as_ref()
                else {
                    continue;
                };
                if held_field != field {
                    continue;
                }
                if let Some(inner) = union(held_inner, inner) {
                    *held = Cow::Owned(Expr::Nested {
                        field,
                        inner: Box::new(inner),
                    });
                    continue 'required;
                }
            }
        }
        merged.push(Cow::Borrowed(expr));
    }
    merged
}

/// Both conditions on one value as sibling keys, or `None` when they name the
/// same key or cannot be written that way: one object cannot hold a key twice.
fn union(first: &Expr, second: &Expr) -> Option<Expr> {
    let mut required = Vec::new();
    conjuncts(std::slice::from_ref(first), &mut required);
    conjuncts(std::slice::from_ref(second), &mut required);
    let mut members: Vec<Expr> = Vec::with_capacity(required.len());
    for expr in required {
        let field = expr.field()?;
        match members.iter_mut().find(|held| held.field() == Some(field)) {
            None => members.push(expr.clone()),
            Some(Expr::Nested { inner: held, .. }) => {
                let Expr::Nested { inner, .. } = expr else {
                    return None;
                };
                **held = union(held, inner)?;
            }
            Some(_) => return None,
        }
    }
    Some(Expr::Group {
        operator: "_and",
        members,
    })
}

/// A conjunction of comparisons on distinct fields renders as sibling keys,
/// the form DefraDB plans against a composite index; `_and` is kept for a
/// field that appears twice and for nested groups. A condition on a related
/// document stays beside that `_and`: inside it DefraDB loads every related
/// document before it filters.
fn distinct_leaves(members: &[&Expr]) -> bool {
    let mut fields = Vec::with_capacity(members.len());
    for member in members {
        let Some(field) = member.field() else {
            return false;
        };
        if fields.contains(&field) {
            return false;
        }
        fields.push(field);
    }
    !members.is_empty()
}

fn render_filter(expr: &Expr, variables: &mut Variables) -> String {
    let mut out = String::from("{");
    render_expr(expr, variables, &mut out);
    out.push('}');
    out
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Direction {
    Asc,
    Desc,
}

impl Direction {
    fn as_str(self) -> &'static str {
        match self {
            Self::Asc => "ASC",
            Self::Desc => "DESC",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct RawSelection {
    body: String,
}

impl RawSelection {
    fn new() -> Self {
        Self {
            body: String::new(),
        }
    }

    fn doc_id() -> Self {
        Self::owned("_docID")
    }

    #[inline(never)]
    fn owned(body: &'static str) -> Self {
        Self {
            body: body.trim().to_owned(),
        }
    }

    #[inline(never)]
    fn field(mut self, name: &'static str) -> Self {
        if !self.body.is_empty() {
            self.body.push(' ');
        }
        self.body.push_str(name);
        self
    }

    #[inline(never)]
    fn nested(mut self, name: &'static str, selection: RawSelection) -> Self {
        if !self.body.is_empty() {
            self.body.push(' ');
        }
        write!(self.body, "{name} {{ {} }}", selection.body).expect("write to string");
        self
    }
}

/// The fields an operation returns. Field lists come from generated constants
/// or from a selection constant an owner already publishes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Selection<C> {
    raw: RawSelection,
    collection: PhantomData<fn() -> C>,
}

impl<C> Selection<C> {
    #[inline(always)]
    fn wrap(raw: RawSelection) -> Self {
        Self {
            raw,
            collection: PhantomData,
        }
    }

    #[inline(always)]
    pub fn all() -> Self
    where
        C: gents_schemas::SelectFields,
    {
        C::select_fields(Self::new())
    }

    #[inline(always)]
    pub fn doc_id() -> Self {
        Self::wrap(RawSelection::doc_id())
    }

    /// The node and session of the session the row is filed under, which
    /// `session::filed_under_named_session` compares with the row's own.
    pub fn filed_session(self) -> Self
    where
        C: gents_schemas::FiledUnderSession,
    {
        use gents_schemas::fields::agent_session as session;
        Self::wrap(
            self.raw.nested(
                "filed_under",
                RawSelection::new()
                    .field(session::NODE_DID.name())
                    .field(session::SESSION_ID.name()),
            ),
        )
    }

    /// A selection text an owner publishes as a constant, such as
    /// `AGENT_REQUEST_FIELDS`. It is never built from runtime values.
    #[inline(always)]
    pub fn owned(body: &'static str) -> Self {
        Self::wrap(RawSelection::owned(body))
    }

    #[inline(always)]
    pub fn field<K>(self, field: Field<C, K>) -> Self {
        Self::wrap(self.raw.field(field.name()))
    }

    #[inline(always)]
    pub fn nested<T>(self, field: Field<C, kind::Relation<T>>, selection: Selection<T>) -> Self
    where
        T: Collection,
    {
        Self::wrap(self.raw.nested(field.name(), selection.raw))
    }

    #[inline(always)]
    pub fn new() -> Self {
        Self::wrap(RawSelection::new())
    }
}

impl<C> Default for Selection<C> {
    #[inline(always)]
    fn default() -> Self {
        Self::new()
    }
}

impl<C> gents_schemas::FieldSelection<C> for Selection<C> {
    #[inline(always)]
    fn field<K>(self, field: Field<C, K>) -> Self {
        Selection::field(self, field)
    }
}

/// A top-level `_docID: {_in: [...]}` naming at least one document or
/// `_docID: {_eq: "..."}` naming a non-empty document (alone or as one member
/// of an `_and`), split from the rest of the filter. An empty list or empty id
/// stays in the filter, where it matches no document; as the `docID` argument
/// it would name none and so read every document.
fn split_doc_ids(expr: &Expr) -> Option<(Value, Option<Expr>)> {
    let extract_doc_ids = |expr: &Expr| -> Option<Value> {
        match expr {
            Expr::Compare {
                field: "_docID",
                operator: "_in",
                value,
                ..
            } if value.as_array().is_some_and(|ids| !ids.is_empty()) => Some(value.clone()),
            Expr::Compare {
                field: "_docID",
                operator: "_eq",
                value: Value::String(id),
                ..
            } if !id.is_empty() => Some(Value::Array(vec![Value::String(id.clone())])),
            _ => None,
        }
    };
    if let Some(ids) = extract_doc_ids(expr) {
        return Some((ids, None));
    }
    match expr {
        Expr::Group {
            operator: "_and",
            members,
        } => {
            let (index, ids) = members
                .iter()
                .enumerate()
                .find_map(|(i, member)| extract_doc_ids(member).map(|ids| (i, ids)))?;
            let rest = members
                .iter()
                .enumerate()
                .filter(|(i, _)| *i != index)
                .map(|(_, member)| member.clone())
                .collect::<Vec<_>>();
            let rest = match rest.len() {
                0 => None,
                1 => rest.into_iter().next(),
                _ => Some(Expr::Group {
                    operator: "_and",
                    members: rest,
                }),
            };
            Some((ids, rest))
        }
        _ => None,
    }
}

#[derive(Debug, Clone, PartialEq)]
struct RawQuery {
    filter: Option<Expr>,
    doc_id: Option<String>,
    order: Vec<(&'static str, Direction)>,
    limit: Option<u64>,
    offset: Option<u64>,
    selection: RawSelection,
    count: bool,
}

impl RawQuery {
    fn select(selection: RawSelection) -> Self {
        Self {
            filter: None,
            doc_id: None,
            order: Vec::new(),
            limit: None,
            offset: None,
            selection,
            count: false,
        }
    }

    fn count() -> Self {
        Self::select(RawSelection::new()).counted()
    }

    fn select_fields(mut self, selection: RawSelection) -> Self {
        self.selection = selection;
        self.count = false;
        self
    }

    #[inline(never)]
    fn counted(mut self) -> Self {
        self.order.clear();
        self.limit = None;
        self.offset = None;
        self.selection = RawSelection::new();
        self.count = true;
        self
    }

    fn is_count(&self) -> bool {
        self.count
    }

    #[inline(never)]
    fn filter(mut self, filter: Expr) -> Self {
        self.filter = Some(Expr::and_opt(self.filter.take(), filter));
        self
    }

    fn doc_id(mut self, doc_id: String) -> Self {
        self.doc_id = Some(doc_id);
        self
    }

    #[inline(never)]
    fn order_by(mut self, field: &'static str, direction: Direction) -> Self {
        self.order.push((field, direction));
        self
    }

    fn limit(mut self, limit: u64) -> Self {
        self.limit = Some(limit);
        self
    }

    fn offset(mut self, offset: u64) -> Self {
        self.offset = Some(offset);
        self
    }

    fn render_root(
        &self,
        collection: &'static str,
        alias: Option<&str>,
        variables: &mut Variables,
    ) -> String {
        self.render_root_paged(collection, alias, variables, None)
    }

    #[inline(never)]
    fn render_root_paged(
        &self,
        collection: &'static str,
        alias: Option<&str>,
        variables: &mut Variables,
        cursor: Option<(u64, Option<&str>)>,
    ) -> String {
        let is_count = self.count && cursor.is_none();
        let mut arguments = Vec::new();
        if let Some((first, after)) = cursor {
            let reference = variables.bind("Int", Value::from(first));
            arguments.push(format!("first: {reference}"));
            if let Some(after) = after {
                let reference = variables.bind("String", Value::String(after.to_owned()));
                arguments.push(format!("after: {reference}"));
            }
        }
        if let Some(doc_id) = self.doc_id.as_ref().filter(|_| !is_count) {
            let reference = variables.bind_doc_id(doc_id);
            arguments.push(format!("docID: {reference}"));
        }
        /* the store answers a `docID` list by direct lookups but scans the
        collection for `_docID: {_in: [...]}`, so a top-level `_in` on the
        document id becomes the argument */
        let hoisted = (self.doc_id.is_none() && !is_count)
            .then(|| self.filter.as_ref().and_then(split_doc_ids))
            .flatten();
        let remaining_filter;
        let own_filter = match hoisted {
            Some((ids, rest)) => {
                let reference = variables.bind("[ID!]", ids);
                arguments.push(format!("docID: {reference}"));
                remaining_filter = rest;
                remaining_filter.as_ref()
            }
            None => self.filter.as_ref(),
        };
        let count_filter = self.doc_id.as_ref().filter(|_| is_count).map(|doc_id| {
            let doc_filter = Expr::compare(
                "_docID",
                "_eq",
                kind::DocId::GRAPHQL,
                Value::String(doc_id.clone()),
            );
            match &self.filter {
                Some(filter) => filter.clone().and(doc_filter),
                None => doc_filter,
            }
        });
        let filter = count_filter.as_ref().or(own_filter);
        if let Some(filter) = filter {
            arguments.push(format!("filter: {}", render_filter(filter, variables)));
        }
        if !self.order.is_empty() {
            let order: Vec<_> = self
                .order
                .iter()
                .map(|(field, direction)| format!("{{{field}: {}}}", direction.as_str()))
                .collect();
            arguments.push(match order.as_slice() {
                [single] => format!("order: {single}"),
                several => format!("order: [{}]", several.join(", ")),
            });
        }
        if cursor.is_none() {
            if let Some(limit) = self.limit {
                let reference = variables.bind("Int", Value::from(limit));
                arguments.push(format!("limit: {reference}"));
            }
            if let Some(offset) = self.offset {
                let reference = variables.bind("Int", Value::from(offset));
                arguments.push(format!("offset: {reference}"));
            }
        }
        if is_count {
            return format!(
                "{}: COUNT({collection}: {{{}}})",
                alias.unwrap_or(collection),
                arguments.join(", ")
            );
        }
        let arguments = if arguments.is_empty() {
            String::new()
        } else {
            format!("({})", arguments.join(", "))
        };
        let alias = alias.map(|alias| format!("{alias}: ")).unwrap_or_default();
        format!(
            "{alias}{collection}{arguments} {{ {} }}",
            self.selection.body
        )
    }

    #[inline(never)]
    fn render(&self, collection: &'static str) -> Rendered {
        let mut variables = Variables::default();
        let root = self.render_root(collection, None, &mut variables);
        Rendered {
            document: format!("query{} {{ {root} }}", variables.header()),
            variables: Value::Object(variables.values),
        }
    }

    #[inline(never)]
    fn render_cursor(&self, collection: &'static str, first: u64, after: Option<&str>) -> Rendered {
        let mut variables = Variables::default();
        let root = self.render_root_paged(collection, None, &mut variables, Some((first, after)));
        Rendered {
            document: format!(
                "query{} {{ _cursor {{ {root} _pageInfo {{ hasNext endCursor }} }} }}",
                variables.header()
            ),
            variables: Value::Object(variables.values),
        }
    }
}

/// A read of collection `C`.
#[derive(Debug, Clone, PartialEq)]
pub struct Query<C> {
    raw: RawQuery,
    collection: PhantomData<fn() -> C>,
}

impl<C> Query<C>
where
    C: Collection,
{
    #[inline(always)]
    fn wrap(raw: RawQuery) -> Self {
        Self {
            raw,
            collection: PhantomData,
        }
    }

    #[inline(always)]
    pub fn select(selection: Selection<C>) -> Self {
        Self::wrap(RawQuery::select(selection.raw))
    }

    #[inline(always)]
    pub fn count() -> Self {
        Self::wrap(RawQuery::count())
    }

    #[inline(always)]
    pub fn select_fields(self, selection: Selection<C>) -> Self {
        Self::wrap(self.raw.select_fields(selection.raw))
    }

    #[inline(always)]
    pub fn counted(self) -> Self {
        Self::wrap(self.raw.counted())
    }

    #[inline(always)]
    pub fn is_count(&self) -> bool {
        self.raw.is_count()
    }

    #[inline(always)]
    pub fn filter(self, filter: Filter<C>) -> Self {
        Self::wrap(self.raw.filter(filter.expr))
    }

    #[inline(always)]
    pub fn doc_id(self, doc_id: impl Into<String>) -> Self {
        Self::wrap(self.raw.doc_id(doc_id.into()))
    }

    #[inline(always)]
    pub fn order_by<K>(self, field: Field<C, K>, direction: Direction) -> Self {
        Self::wrap(self.raw.order_by(field.name(), direction))
    }

    #[inline(always)]
    pub fn limit(self, limit: u64) -> Self {
        Self::wrap(self.raw.limit(limit))
    }

    #[inline(always)]
    pub fn offset(self, offset: u64) -> Self {
        Self::wrap(self.raw.offset(offset))
    }

    #[inline(always)]
    pub fn render(&self) -> Rendered {
        self.raw.render(C::NAME)
    }

    /// One page of a DefraDB `_cursor` read: `first` rows after the `after`
    /// token, with `_pageInfo { hasNext endCursor }`. The order must be one
    /// DefraDB can seek, `_docID` or an indexed field; `limit` and `offset`
    /// do not apply to a cursor and are left out.
    #[inline(always)]
    pub fn render_cursor(&self, first: u64, after: Option<&str>) -> Rendered {
        self.raw.render_cursor(C::NAME, first, after)
    }
}

/// Several reads in one document, each under its own alias, so they observe
/// one snapshot.
#[derive(Debug, Default)]
pub struct QuerySet {
    roots: Vec<String>,
    variables: Variables,
}

impl QuerySet {
    pub fn new() -> Self {
        Self::default()
    }

    #[inline(never)]
    fn push_root(&mut self, collection: &'static str, alias: Option<&str>, query: &RawQuery) {
        let root = query.render_root(collection, alias, &mut self.variables);
        self.roots.push(root);
    }

    #[inline(never)]
    fn push_indexed(&mut self, collection: &'static str, index: usize, query: &RawQuery) {
        let alias = format!("view_{index}");
        self.push_root(collection, Some(&alias), query);
    }

    #[inline(always)]
    pub fn root<C>(mut self, alias: &'static str, query: &Query<C>) -> Self
    where
        C: Collection,
    {
        self.push_root(C::NAME, Some(alias), &query.raw);
        self
    }

    #[inline(always)]
    pub fn indexed<C>(mut self, index: usize, query: &Query<C>) -> Self
    where
        C: Collection,
    {
        self.push_indexed(C::NAME, index, &query.raw);
        self
    }

    /// A root answered under its collection name.
    #[inline(always)]
    pub fn plain<C>(mut self, query: &Query<C>) -> Self
    where
        C: Collection,
    {
        self.push_root(C::NAME, None, &query.raw);
        self
    }

    pub fn render(self) -> Rendered {
        Rendered {
            document: format!(
                "query{} {{ {} }}",
                self.variables.header(),
                self.roots.join(" ")
            ),
            variables: Value::Object(self.variables.values),
        }
    }
}

/// A Rust value assignable to a field of kind `K`.
pub trait Assign<K> {
    fn into_json(self) -> Value;
}

impl<K, V> Assign<K> for V
where
    V: Scalar<K>,
{
    fn into_json(self) -> Value {
        Scalar::into_json(self)
    }
}

#[derive(Debug, Clone, PartialEq)]
struct RawInput {
    fields: Map<String, Value>,
}

impl RawInput {
    fn new() -> Self {
        Self { fields: Map::new() }
    }

    #[inline(never)]
    fn set(mut self, field: &'static str, value: Value) -> Self {
        self.fields.insert(field.to_owned(), value);
        self
    }

    #[inline(never)]
    fn set_list(mut self, field: &'static str, values: Vec<Value>) -> Self {
        let value = if values.is_empty() {
            Value::Null
        } else {
            Value::Array(values)
        };
        self.fields.insert(field.to_owned(), value);
        self
    }

    fn is_empty(&self) -> bool {
        self.fields.is_empty()
    }

    #[inline(never)]
    fn from_serialized(row: Value) -> Self {
        Self {
            fields: match row {
                Value::Object(fields) => fields,
                _ => Map::new(),
            },
        }
    }
}

/// The fields a create or update writes to collection `C`.
#[derive(Debug, Clone, PartialEq)]
pub struct Input<C> {
    raw: RawInput,
    collection: PhantomData<fn() -> C>,
}

impl<C> Default for Input<C> {
    #[inline(always)]
    fn default() -> Self {
        Self::new()
    }
}

impl<C> Input<C> {
    #[inline(always)]
    fn wrap(raw: RawInput) -> Self {
        Self {
            raw,
            collection: PhantomData,
        }
    }

    #[inline(always)]
    pub fn new() -> Self {
        Self::wrap(RawInput::new())
    }

    #[inline(always)]
    pub fn set<K, V>(self, field: Field<C, K>, value: V) -> Self
    where
        V: Assign<K>,
    {
        Self::wrap(self.raw.set(field.name(), value.into_json()))
    }

    /// Assigns the value when present and writes an explicit null otherwise.
    #[inline(always)]
    pub fn set_optional<K, V>(self, field: Field<C, K>, value: Option<V>) -> Self
    where
        V: Assign<K>,
    {
        Self::wrap(self.raw.set(
            field.name(),
            value.map(Assign::into_json).unwrap_or(Value::Null),
        ))
    }

    #[inline(always)]
    pub fn set_null<K>(self, field: Field<C, K>) -> Self {
        Self::wrap(self.raw.set(field.name(), Value::Null))
    }

    /// DefraDB rejects an empty list literal for a nillable list field, so an
    /// empty list is written as null.
    pub fn set_list<V, I>(self, field: Field<C, kind::StrList>, values: I) -> Self
    where
        V: Into<String>,
        I: IntoIterator<Item = V>,
    {
        Self::wrap(
            self.raw.set_list(
                field.name(),
                values
                    .into_iter()
                    .map(|value| Value::String(value.into()))
                    .collect(),
            ),
        )
    }

    #[inline(always)]
    pub fn is_empty(&self) -> bool {
        self.raw.is_empty()
    }

    /// An input a canonical row type already serializes field for field. The
    /// row type owns the names; a serialized value that is not an object
    /// writes nothing.
    #[inline(always)]
    pub fn from_serialized(row: Value) -> Self {
        Self::wrap(RawInput::from_serialized(row))
    }
}

fn input_type(collection: &'static str) -> String {
    format!("{collection}MutationInputArg!")
}

#[derive(Debug, Clone, PartialEq)]
struct RawCreate {
    input: RawInput,
    selection: RawSelection,
}

impl RawCreate {
    fn new(input: RawInput) -> Self {
        Self {
            input,
            selection: RawSelection::doc_id(),
        }
    }

    fn returning(mut self, selection: RawSelection) -> Self {
        self.selection = selection;
        self
    }

    #[inline(never)]
    fn render(&self, collection: &'static str) -> Rendered {
        let mut variables = Variables::default();
        let input = variables.bind(
            &input_type(collection),
            Value::Object(self.input.fields.clone()),
        );
        Rendered {
            document: format!(
                "mutation{} {{ create_{collection}(input: {input}) {{ {} }} }}",
                variables.header(),
                self.selection.body
            ),
            variables: Value::Object(variables.values),
        }
    }
}

/// Creates one document in collection `C`.
#[derive(Debug, Clone, PartialEq)]
pub struct Create<C> {
    raw: RawCreate,
    collection: PhantomData<fn() -> C>,
}

impl<C> Create<C>
where
    C: Collection,
{
    #[inline(always)]
    fn wrap(raw: RawCreate) -> Self {
        Self {
            raw,
            collection: PhantomData,
        }
    }

    #[inline(always)]
    pub fn new(input: Input<C>) -> Self {
        Self::wrap(RawCreate::new(input.raw))
    }

    #[inline(always)]
    pub fn returning(self, selection: Selection<C>) -> Self {
        Self::wrap(self.raw.returning(selection.raw))
    }

    #[inline(always)]
    pub fn render(&self) -> Rendered {
        self.raw.render(C::NAME)
    }
}

#[derive(Debug, Clone, PartialEq)]
struct RawUpdate {
    doc_id: Option<String>,
    filter: Option<Expr>,
    input: RawInput,
    selection: RawSelection,
}

impl RawUpdate {
    fn doc(doc_id: String, input: RawInput) -> Self {
        Self {
            doc_id: Some(doc_id),
            filter: None,
            input,
            selection: RawSelection::doc_id(),
        }
    }

    fn matching(filter: Expr, input: RawInput) -> Self {
        Self {
            doc_id: None,
            filter: Some(filter),
            input,
            selection: RawSelection::doc_id(),
        }
    }

    #[inline(never)]
    fn filter(mut self, filter: Expr) -> Self {
        self.filter = Some(Expr::and_opt(self.filter.take(), filter));
        self
    }

    fn returning(mut self, selection: RawSelection) -> Self {
        self.selection = selection;
        self
    }

    #[inline(never)]
    fn render(&self, collection: &'static str) -> Rendered {
        let mut variables = Variables::default();
        let mut arguments = Vec::new();
        if let Some(doc_id) = &self.doc_id {
            let reference = variables.bind_doc_id(doc_id);
            arguments.push(format!("docID: {reference}"));
        }
        if let Some(filter) = &self.filter {
            arguments.push(format!("filter: {}", render_filter(filter, &mut variables)));
        }
        let input = variables.bind(
            &input_type(collection),
            Value::Object(self.input.fields.clone()),
        );
        arguments.push(format!("input: {input}"));
        Rendered {
            document: format!(
                "mutation{} {{ update_{collection}({}) {{ {} }} }}",
                variables.header(),
                arguments.join(", "),
                self.selection.body
            ),
            variables: Value::Object(variables.values),
        }
    }
}

/// Updates the documents of collection `C` that the document ID and filter
/// select. The filter is the compare half of a compare-and-set: an update that
/// matches nothing returns no rows and writes nothing.
#[derive(Debug, Clone, PartialEq)]
pub struct Update<C> {
    raw: RawUpdate,
    collection: PhantomData<fn() -> C>,
}

impl<C> Update<C>
where
    C: Collection,
{
    #[inline(always)]
    fn wrap(raw: RawUpdate) -> Self {
        Self {
            raw,
            collection: PhantomData,
        }
    }

    #[inline(always)]
    pub fn doc(doc_id: impl Into<String>, input: Input<C>) -> Self {
        Self::wrap(RawUpdate::doc(doc_id.into(), input.raw))
    }

    #[inline(always)]
    pub fn matching(filter: Filter<C>, input: Input<C>) -> Self {
        Self::wrap(RawUpdate::matching(filter.expr, input.raw))
    }

    #[inline(always)]
    pub fn filter(self, filter: Filter<C>) -> Self {
        Self::wrap(self.raw.filter(filter.expr))
    }

    #[inline(always)]
    pub fn returning(self, selection: Selection<C>) -> Self {
        Self::wrap(self.raw.returning(selection.raw))
    }

    #[inline(always)]
    pub fn render(&self) -> Rendered {
        self.raw.render(C::NAME)
    }
}

#[derive(Debug, Clone, PartialEq)]
struct RawDelete {
    doc_id: Option<String>,
    filter: Option<Expr>,
}

impl RawDelete {
    fn doc(doc_id: String) -> Self {
        Self {
            doc_id: Some(doc_id),
            filter: None,
        }
    }

    fn matching(filter: Expr) -> Self {
        Self {
            doc_id: None,
            filter: Some(filter),
        }
    }

    #[inline(never)]
    fn filter(mut self, filter: Expr) -> Self {
        self.filter = Some(Expr::and_opt(self.filter.take(), filter));
        self
    }

    #[inline(never)]
    fn render(&self, collection: &'static str) -> Rendered {
        let mut variables = Variables::default();
        let mut arguments = Vec::new();
        if let Some(doc_id) = &self.doc_id {
            let reference = variables.bind_doc_id(doc_id);
            arguments.push(format!("docID: {reference}"));
        }
        if let Some(filter) = &self.filter {
            arguments.push(format!("filter: {}", render_filter(filter, &mut variables)));
        }
        Rendered {
            document: format!(
                "mutation{} {{ delete_{collection}({}) {{ _docID }} }}",
                variables.header(),
                arguments.join(", ")
            ),
            variables: Value::Object(variables.values),
        }
    }
}

/// Deletes the documents of collection `C` that the document ID and filter
/// select.
#[derive(Debug, Clone, PartialEq)]
pub struct Delete<C> {
    raw: RawDelete,
    collection: PhantomData<fn() -> C>,
}

impl<C> Delete<C>
where
    C: Collection,
{
    #[inline(always)]
    fn wrap(raw: RawDelete) -> Self {
        Self {
            raw,
            collection: PhantomData,
        }
    }

    #[inline(always)]
    pub fn doc(doc_id: impl Into<String>) -> Self {
        Self::wrap(RawDelete::doc(doc_id.into()))
    }

    #[inline(always)]
    pub fn matching(filter: Filter<C>) -> Self {
        Self::wrap(RawDelete::matching(filter.expr))
    }

    #[inline(always)]
    pub fn filter(self, filter: Filter<C>) -> Self {
        Self::wrap(self.raw.filter(filter.expr))
    }

    #[inline(always)]
    pub fn render(&self) -> Rendered {
        self.raw.render(C::NAME)
    }
}

/// Typed reads of one returned row.
pub trait Decode {
    type Output<'a>;
    fn decode(value: &Value) -> Option<Self::Output<'_>>;
}

macro_rules! decode_str {
    ($($kind:ident),*) => {
        $(
            impl Decode for kind::$kind {
                type Output<'a> = &'a str;
                fn decode(value: &Value) -> Option<&str> {
                    value.as_str()
                }
            }
        )*
    };
}

decode_str!(Str, DateTime, DocId);

impl Decode for kind::Int {
    type Output<'a> = i64;
    fn decode(value: &Value) -> Option<i64> {
        value.as_i64()
    }
}

impl Decode for kind::Bool {
    type Output<'a> = bool;
    fn decode(value: &Value) -> Option<bool> {
        value.as_bool()
    }
}

impl Decode for kind::Float {
    type Output<'a> = f64;
    fn decode(value: &Value) -> Option<f64> {
        value.as_f64()
    }
}

impl Decode for kind::Json {
    type Output<'a> = &'a Value;
    fn decode(value: &Value) -> Option<&Value> {
        (!value.is_null()).then_some(value)
    }
}

impl Decode for kind::StrList {
    type Output<'a> = Vec<&'a str>;
    fn decode(value: &Value) -> Option<Vec<&str>> {
        value.as_array()?.iter().map(Value::as_str).collect()
    }
}

/// Reads `field` from a row an operation on collection `C` returned. Absent,
/// null and wrongly typed values all read as `None`.
#[inline(always)]
pub fn get<'a, C, K>(row: &'a Value, field: Field<C, K>) -> Option<K::Output<'a>>
where
    K: Decode,
{
    K::decode(row.get(field.name())?)
}

/// The rows a read returned under `root`: the collection name, or an alias
/// from a [`QuerySet`]. Mutation rows go through the store's mutation
/// response owner, because DefraDB answers a `create_` under `add_`.
pub fn rows<'a>(response: &'a Value, root: &str) -> &'a [Value] {
    response
        .get("data")
        .unwrap_or(response)
        .get(root)
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use gents_schemas::fields::agent_request as request;
    use serde_json::json;

    #[test]
    fn query_binds_every_value_as_a_variable() {
        let hostile = "x\" }) { _docID } #";
        let rendered = Query::select(Selection::new().field(request::REQUEST_ID))
            .filter(Filter::eq(request::NODE_DID, hostile))
            .filter(Filter::any_of(
                request::LIFECYCLE_STATE,
                ["pending", "claimed"],
            ))
            .filter(Filter::is_null(request::TERMINALIZED_AT))
            .order_by(request::CREATED_AT, Direction::Desc)
            .limit(5)
            .render();
        assert_eq!(
            rendered.document,
            "query($v0: String, $v1: [String!], $v2: Int) { AgentRequest(filter: {node_did: {_eq: $v0}, lifecycle_state: {_in: $v1}, terminalized_at: {_eq: null}}, order: {created_at: DESC}, limit: $v2) { request_id } }"
        );
        assert_eq!(
            rendered.variables,
            json!({"v0": hostile, "v1": ["pending", "claimed"], "v2": 5})
        );
        assert!(!rendered.document.contains(hostile));
    }

    /// The store answers `_eq` on a document id by direct lookup but scans
    /// the collection for `_in`, even with one value.
    #[test]
    fn one_value_of_a_set_is_compared_with_eq() {
        let rendered = Query::select(Selection::doc_id())
            .filter(Filter::any_of(request::LIFECYCLE_STATE, ["pending"]))
            .render();
        assert_eq!(
            rendered.document,
            "query($v0: String) { AgentRequest(filter: {lifecycle_state: {_eq: $v0}}) { _docID } }"
        );
        assert_eq!(rendered.variables, json!({"v0": "pending"}));
    }

    /// The store answers a `docID` list by direct lookups but scans the
    /// collection for `_docID: {_in: [...]}`.
    #[test]
    fn a_top_level_set_of_document_ids_is_the_doc_id_argument() {
        let alone = Query::select(Selection::doc_id())
            .filter(Filter::any_of(request::DOC_ID, ["a", "b"]))
            .render();
        assert_eq!(
            alone.document,
            "query($v0: [ID!]) { AgentRequest(docID: $v0) { _docID } }"
        );
        assert_eq!(alone.variables, json!({"v0": ["a", "b"]}));
        let parsed = query::parse_query(&alone.document).unwrap();
        assert!(parsed[0].filter.is_none());

        let with_rest = Query::select(Selection::doc_id())
            .filter(Filter::eq(request::NODE_DID, "node"))
            .filter(Filter::any_of(request::DOC_ID, ["a", "b"]))
            .render();
        assert_eq!(
            with_rest.document,
            "query($v0: [ID!], $v1: String) { AgentRequest(docID: $v0, filter: {node_did: {_eq: $v1}}) { _docID } }"
        );
        assert_eq!(with_rest.variables, json!({"v0": ["a", "b"], "v1": "node"}));

        let single_eq = Query::select(Selection::doc_id())
            .filter(Filter::eq(request::DOC_ID, "a"))
            .render();
        assert_eq!(
            single_eq.document,
            "query($v0: [ID!]) { AgentRequest(docID: $v0) { _docID } }"
        );
        assert_eq!(single_eq.variables, json!({"v0": ["a"]}));

        let single_any_of = Query::select(Selection::doc_id())
            .filter(Filter::any_of(request::DOC_ID, ["a"]))
            .render();
        assert_eq!(
            single_any_of.document,
            "query($v0: [ID!]) { AgentRequest(docID: $v0) { _docID } }"
        );
        assert_eq!(single_any_of.variables, json!({"v0": ["a"]}));
    }

    /// An empty set names no document: it stays a filter that matches none,
    /// never an empty `docID` argument that would read every document.
    #[test]
    fn an_empty_set_of_document_ids_stays_in_the_filter() {
        let rendered = Query::select(Selection::doc_id())
            .filter(Filter::any_of(request::DOC_ID, Vec::<&str>::new()))
            .render();
        assert_eq!(
            rendered.document,
            "query($v0: [ID!]) { AgentRequest(filter: {_docID: {_in: $v0}}) { _docID } }"
        );
    }

    /// DefraDB rejects several fields in one order object; a multi-field
    /// order is a list of single-field objects, applied in order.
    #[test]
    fn a_multi_field_order_renders_one_object_per_field() {
        let rendered = Query::select(Selection::doc_id())
            .order_by(request::CREATED_AT, Direction::Desc)
            .order_by(request::REQUEST_ID, Direction::Asc)
            .render();
        assert_eq!(
            rendered.document,
            "query { AgentRequest(order: [{created_at: DESC}, {request_id: ASC}]) { _docID } }"
        );
    }

    #[test]
    fn multi_field_order_round_trips_through_defradb_parser() {
        let rendered = Query::select(Selection::new().field(request::REQUEST_ID))
            .order_by(request::CREATED_AT, Direction::Desc)
            .order_by(request::DOC_ID, Direction::Asc)
            .render();
        let parsed = query::parse_query(&rendered.document).unwrap();
        let order = parsed[0].order_by.as_ref().unwrap();
        assert_eq!(order.conditions.len(), 2);
        assert_eq!(order.conditions[0].fields, vec![request::CREATED_AT.name()]);
        assert_eq!(order.conditions[1].fields, vec![request::DOC_ID.name()]);
        assert_eq!(
            order.conditions[0].direction,
            query::mapper::OrderDirection::Desc
        );
        assert_eq!(
            order.conditions[1].direction,
            query::mapper::OrderDirection::Asc
        );
    }

    #[test]
    fn a_repeated_field_keeps_an_explicit_conjunction() {
        let rendered = Query::select(Selection::doc_id())
            .filter(Filter::ge(request::CREATED_AT, "a"))
            .filter(Filter::lt(request::CREATED_AT, "b"))
            .render();
        assert_eq!(
            rendered.document,
            "query($v0: String, $v1: String) { AgentRequest(filter: {_and: [{created_at: {_ge: $v0}}, {created_at: {_lt: $v1}}]}) { _docID } }"
        );
    }

    #[test]
    fn conditions_on_one_json_value_under_different_keys_render_as_one_object() {
        use gents_schemas::fields::agent_output_segment as segment;
        const KEY: JsonPath<segment::Doc, kind::Str> = JsonPath::new(segment::SOURCE, &["key"]);
        const KIND: JsonPath<segment::Doc, kind::Str> = JsonPath::new(segment::SOURCE, &["kind"]);
        let rendered = Query::select(Selection::doc_id())
            .filter(Filter::json_eq(KEY, "context").and(Filter::json_eq(KIND, "authored")))
            .filter(filed_under_session("did:node", "s1"))
            .render();
        assert_eq!(
            rendered.document,
            "query($v0: String, $v1: String, $v2: String, $v3: String) { AgentOutputSegment(filter: {source: {key: {_eq: $v0}, kind: {_eq: $v1}}, filed_under: {node_did: {_eq: $v2}, session_id: {_eq: $v3}}}) { _docID } }"
        );

        let conflicting = Query::select(Selection::doc_id())
            .filter(Filter::json_eq(KIND, "tool_call").and(Filter::json_eq(KIND, "authored")))
            .render();
        assert_eq!(
            conflicting.document,
            "query($v0: String, $v1: String) { AgentOutputSegment(filter: {_and: [{source: {kind: {_eq: $v0}}}, {source: {kind: {_eq: $v1}}}]}) { _docID } }"
        );
    }

    #[test]
    fn a_filed_session_stays_beside_an_explicit_conjunction() {
        let rendered = Query::select(Selection::doc_id())
            .filter(
                Filter::eq(request::SESSION_ID, "s1").and(filed_under_session("did:node", "s1")),
            )
            .filter(Filter::any([
                Filter::eq(request::REQUEST_ID, "a"),
                Filter::is_null(request::REQUEST_ID),
            ]))
            .filter(filed_under_session("did:node", "s1"))
            .render();
        assert_eq!(
            rendered.document,
            "query($v0: String, $v1: String, $v2: String, $v3: String) { AgentRequest(filter: {filed_under: {node_did: {_eq: $v0}, session_id: {_eq: $v1}}, _and: [{session_id: {_eq: $v2}}, {_or: [{request_id: {_eq: $v3}}, {request_id: {_eq: null}}]}]}) { _docID } }"
        );
    }

    #[test]
    fn session_scope_matches_the_string_fragment_it_replaces() {
        use gents_schemas::fields::agent_message as message;
        let scoped = Query::select(Selection::new().field(message::SEQUENCE))
            .filter(session_scope("did:node", "s1", None))
            .render();
        assert_eq!(
            scoped.document,
            "query($v0: String, $v1: String, $v2: String, $v3: String) { AgentMessage(filter: {node_did: {_eq: $v0}, session_id: {_eq: $v1}, requester_did: {_eq: null}, filed_under: {node_did: {_eq: $v2}, session_id: {_eq: $v3}}}) { sequence } }"
        );
        let requester = Query::<message::Doc>::select(Selection::doc_id())
            .filter(session_scope("did:node", "s1", Some("did:user")))
            .render();
        assert_eq!(
            requester.variables,
            json!({"v0": "did:node", "v1": "s1", "v2": "did:user", "v3": "did:node", "v4": "s1"})
        );
    }

    #[test]
    fn a_conditional_write_sends_both_the_document_and_relation_filter() {
        use gents_schemas::fields::agent_message as message;
        let filter =
            || filed_under_session("did:node", "s1").and(Filter::eq(message::MESSAGE_KEY, "key"));
        let named = "docID: $v0, filter: {filed_under: {node_did: {_eq: $v1}, session_id: {_eq: $v2}}, message_key: {_eq: $v3}}";
        let update = Update::<message::Doc>::doc("bae-1", Input::new().set(message::ROLE, "user"))
            .filter(filter())
            .render();
        assert!(
            update
                .document
                .contains(&format!("update_AgentMessage({named}, input: $v4)")),
            "{}",
            update.document
        );
        assert_eq!(update.variables["v0"], json!(["bae-1"]));
        let delete = Delete::<message::Doc>::doc("bae-1")
            .filter(filter())
            .render();
        assert!(
            delete
                .document
                .contains(&format!("delete_AgentMessage({named})")),
            "{}",
            delete.document
        );
        assert_eq!(delete.variables["v0"], json!(["bae-1"]));
    }

    #[test]
    fn update_is_a_compare_and_set_over_variables() {
        let rendered = Update::doc(
            "bae-1",
            Input::new()
                .set(request::LIFECYCLE_STATE, "failed")
                .set(request::TERMINAL_REDRIVE_ATTEMPTS, 0)
                .set(request::TERMINAL_OUTPUT, json!({"kind": "no_message"}))
                .set_null(request::CLAIMED_AT),
        )
        .filter(Filter::eq(request::LIFECYCLE_STATE, "pending"))
        .returning(Selection::doc_id().field(request::REQUEST_ID))
        .render();
        assert_eq!(
            rendered.document,
            "mutation($v0: [ID!], $v1: String, $v2: AgentRequestMutationInputArg!) { update_AgentRequest(docID: $v0, filter: {lifecycle_state: {_eq: $v1}}, input: $v2) { _docID request_id } }"
        );
        assert_eq!(
            rendered.variables,
            json!({
                "v0": ["bae-1"],
                "v1": "pending",
                "v2": {
                    "lifecycle_state": "failed",
                    "terminal_redrive_attempts": 0,
                    "terminal_output": {"kind": "no_message"},
                    "claimed_at": null
                }
            })
        );
    }

    #[test]
    fn query_set_shares_one_variable_namespace() {
        let newest = Query::select(Selection::new().field(request::CREATED_AT))
            .filter(Filter::eq(request::SESSION_ID, "s"))
            .limit(1);
        let pending = Query::select(Selection::doc_id())
            .filter(Filter::eq(request::LIFECYCLE_STATE, "pending"));
        let rendered = QuerySet::new()
            .root("newest", &newest)
            .root("pending", &pending)
            .render();
        assert_eq!(
            rendered.document,
            "query($v0: String, $v1: Int, $v2: String) { newest: AgentRequest(filter: {session_id: {_eq: $v0}}, limit: $v1) { created_at } pending: AgentRequest(filter: {lifecycle_state: {_eq: $v2}}) { _docID } }"
        );
        assert_eq!(
            rendered.variables,
            json!({"v0": "s", "v1": 1, "v2": "pending"})
        );
    }

    #[test]
    fn rows_and_fields_decode_by_kind() {
        let response = json!({"data": {"AgentRequest": [
            {"request_id": "r1", "request_hop": 2, "relationships_pending": true, "input": {"a": 1}}
        ]}});
        let row = &rows(&response, "AgentRequest")[0];
        assert_eq!(get(row, request::REQUEST_ID), Some("r1"));
        assert_eq!(get(row, request::REQUEST_HOP), Some(2));
        assert_eq!(get(row, request::RELATIONSHIPS_PENDING), Some(true));
        assert_eq!(get(row, request::INPUT), Some(&json!({"a": 1})));
        assert_eq!(get(row, request::CLAIMED_AT), None);
        assert!(rows(&response, "Missing").is_empty());
    }

    #[test]
    fn empty_list_input_is_written_as_null() {
        use gents_schemas::fields::tools;
        let empty = Create::new(Input::new().set_list(tools::TAGS, Vec::<String>::new())).render();
        assert_eq!(empty.variables, json!({"v0": {"tags": null}}));
        let filled = Create::new(Input::new().set_list(tools::TAGS, ["a"])).render();
        assert_eq!(filled.variables, json!({"v0": {"tags": ["a"]}}));
        assert_eq!(
            filled.document,
            "mutation($v0: ToolsMutationInputArg!) { create_Tools(input: $v0) { _docID } }"
        );
    }

    #[test]
    fn render_cursor_omits_limit_offset_and_count() {
        let paged = Query::select(Selection::new().field(request::REQUEST_ID))
            .filter(Filter::eq(request::NODE_DID, "node"))
            .order_by(request::DOC_ID, Direction::Asc)
            .limit(10)
            .offset(20)
            .render_cursor(25, Some("tok-1"));
        assert_eq!(
            paged.document,
            "query($v0: Int, $v1: String, $v2: String) { _cursor { AgentRequest(first: $v0, after: $v1, filter: {node_did: {_eq: $v2}}, order: {_docID: ASC}) { request_id } _pageInfo { hasNext endCursor } } }"
        );
        assert_eq!(
            paged.variables,
            json!({"v0": 25, "v1": "tok-1", "v2": "node"})
        );

        let from_counted = Query::select(Selection::doc_id())
            .filter(Filter::eq(request::NODE_DID, "node"))
            .counted()
            .render_cursor(5, None);
        assert_eq!(
            from_counted.document,
            "query($v0: Int, $v1: String) { _cursor { AgentRequest(first: $v0, filter: {node_did: {_eq: $v1}}) {  } _pageInfo { hasNext endCursor } } }"
        );
        assert_eq!(from_counted.variables, json!({"v0": 5, "v1": "node"}));
    }

    #[test]
    fn count_with_doc_id_merges_into_filter() {
        let rendered = Query::count()
            .filter(Filter::eq(request::NODE_DID, "node"))
            .doc_id("bae-1")
            .render();
        assert_eq!(
            rendered.document,
            "query($v0: String, $v1: ID) { AgentRequest: COUNT(AgentRequest: {filter: {node_did: {_eq: $v0}, _docID: {_eq: $v1}}}) }"
        );
        assert_eq!(rendered.variables, json!({"v0": "node", "v1": "bae-1"}));
    }
}
