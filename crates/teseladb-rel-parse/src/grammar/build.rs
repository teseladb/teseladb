//! Translated from the functions at the end of parser/gram.y and from nodes/makefuncs.c of the reference (see NOTICE): what
//! makes the nodes, and the lists of the rules.

use teseladb_rel_core::ids::pg_class::RELPERSISTENCE_PERMANENT;
use teseladb_rel_core::{Oid, SqlResult};
use teseladb_rel_nodes::*;

use super::mismatch;

/// What can be a name in a node.
pub trait Name {
    /// The name.
    fn name(self) -> Option<String>;
}

impl Name for &str {
    fn name(self) -> Option<String> {
        Some(self.to_owned())
    }
}

impl Name for String {
    fn name(self) -> Option<String> {
        Some(self)
    }
}

impl Name for Option<String> {
    fn name(self) -> Option<String> {
        self
    }
}

/// The text of a name, or nothing.
pub fn text(name: &Option<String>) -> &str {
    name.as_deref().unwrap_or_default()
}

/// Whether a name is a word, whatever its case.
pub fn is_word(name: &Option<String>, word: &str) -> bool {
    text(name).eq_ignore_ascii_case(word)
}

/// A `String`.
pub fn string(name: impl Name) -> Node {
    Node::String(name.name().unwrap_or_default())
}

/// A `Float`.
pub fn float(text: Option<String>) -> Node {
    Node::Float(text.unwrap_or_default())
}

/// A struct as an element of a list.
pub fn elem<T>(node: Option<Box<T>>) -> Node
where
    Node: From<T>,
{
    node.map_or(Node::Null, |n| Node::from(*n))
}

/// A node as an element of a list.
pub fn elem_of(node: Option<Node>) -> Node {
    node.unwrap_or_default()
}

/// A list as a node; an empty one is nothing.
pub fn list_node(list: Vec<Node>) -> Option<Node> {
    if list.is_empty() { None } else { Some(Node::List(list)) }
}

/// A node as a list; nothing is an empty one.
pub fn node_list(node: Option<Node>) -> Vec<Node> {
    match node {
        Some(Node::List(list)) => list,
        None | Some(Node::Null) => Vec::new(),
        Some(node) => vec![node],
    }
}

/// A list with one more at its end.
pub fn append(mut list: Vec<Node>, node: Node) -> Vec<Node> {
    list.push(node);
    list
}

/// A list with one more at its start.
pub fn lcons(node: Node, mut list: Vec<Node>) -> Vec<Node> {
    list.insert(0, node);
    list
}

/// Two lists as one.
pub fn concat(mut list: Vec<Node>, mut more: Vec<Node>) -> Vec<Node> {
    list.append(&mut more);
    list
}

/// The first of a list.
pub fn first(list: &[Node]) -> Option<Node> {
    nth(list, 0)
}

/// The last of a list.
pub fn last(list: &[Node]) -> Option<Node> {
    list.last().cloned()
}

/// One of a list; `Null` is nothing.
pub fn nth(list: &[Node], at: usize) -> Option<Node> {
    list.get(at).filter(|n| !matches!(n, Node::Null)).cloned()
}

/// A list with another first element.
pub fn with_first(mut list: Vec<Node>, node: Option<Node>) -> Vec<Node> {
    if let Some(first) = list.first_mut() {
        *first = elem_of(node);
    }
    list
}

/// What has to be there.
pub fn need<T>(value: Option<T>) -> SqlResult<T> {
    value.ok_or_else(|| mismatch("node"))
}

/// What has to be there, to change it.
pub fn need_mut<T>(value: &mut Option<T>) -> SqlResult<&mut T> {
    value.as_mut().ok_or_else(|| mismatch("node"))
}

/// A node of a kind.
pub fn cast<T: TryFrom<Node, Error = Node>>(node: Option<Node>) -> SqlResult<T> {
    T::try_from(need(node)?).map_err(|_| mismatch(std::any::type_name::<T>()))
}

/// A node of a kind, or nothing.
pub fn cast_opt<T: TryFrom<Node, Error = Node>>(node: Option<Node>) -> SqlResult<Option<Box<T>>> {
    node.map(|n| cast(Some(n)).map(Box::new)).transpose()
}

/// The value of an enumeration a rule keeps as a number.
pub fn enum_of<T: TextEnum>(number: i32) -> SqlResult<T> {
    T::from_number(number).ok_or_else(|| mismatch("value of its enumeration"))
}

/// The number of an `Integer`, or of a constant with one.
pub fn int_val(node: &Option<Node>) -> SqlResult<i32> {
    match node {
        Some(Node::Integer(n)) => Ok(*n),
        Some(Node::A_Const(c)) => match c.val {
            Node::Integer(n) => Ok(n),
            _ => Err(mismatch("number")),
        },
        _ => Err(mismatch("number")),
    }
}

/// The text of a `String`.
pub fn str_val(node: &Option<Node>) -> SqlResult<String> {
    node.as_ref().and_then(Node::as_string).map(str::to_owned).ok_or_else(|| mismatch("text"))
}

/// The names of a list with points between them.
pub fn name_list(names: &[Node]) -> String {
    let names: Vec<&str> = names.iter().map(|n| n.as_string().unwrap_or("*")).collect();
    names.join(".")
}

/// `INTERVAL_MASK`.
pub fn interval_mask(part: i32) -> i32 {
    1 << part
}

/// `makeDefElem`.
pub fn def_elem(name: impl Name, arg: Option<Node>, location: i32) -> DefElem {
    def_elem_extended(None, name, arg, DefElemAction::DefelemUnspec, location)
}

/// `makeDefElemExtended`.
pub fn def_elem_extended(
    defnamespace: Option<String>,
    name: impl Name,
    arg: Option<Node>,
    defaction: DefElemAction,
    location: i32,
) -> DefElem {
    DefElem { defnamespace, defname: name.name(), arg, defaction, location }
}

/// `makeA_Expr`.
pub fn a_expr(
    kind: A_Expr_Kind,
    name: Vec<Node>,
    lexpr: Option<Node>,
    rexpr: Option<Node>,
    location: i32,
) -> A_Expr {
    A_Expr { kind, name, lexpr, rexpr, location, ..A_Expr::default() }
}

/// `makeSimpleA_Expr`.
pub fn simple_a_expr(
    kind: A_Expr_Kind,
    name: impl Name,
    lexpr: Option<Node>,
    rexpr: Option<Node>,
    location: i32,
) -> A_Expr {
    a_expr(kind, vec![string(name)], lexpr, rexpr, location)
}

fn constant(val: Node, location: i32) -> Option<Node> {
    Some(A_Const { val, isnull: false, location }.into())
}

/// `makeIntConst`.
pub fn int_const(value: i32, location: i32) -> Option<Node> {
    constant(Node::Integer(value), location)
}

/// `makeFloatConst`.
pub fn float_const(value: Option<String>, location: i32) -> Option<Node> {
    constant(float(value), location)
}

/// `makeStringConst`.
pub fn string_const(value: impl Name, location: i32) -> Option<Node> {
    constant(string(value), location)
}

/// `makeBitStringConst`.
pub fn bit_string_const(value: Option<String>, location: i32) -> Option<Node> {
    constant(Node::BitString(value.unwrap_or_default()), location)
}

/// `makeBoolAConst`.
pub fn bool_const(value: bool, location: i32) -> Option<Node> {
    constant(Node::Boolean(value), location)
}

/// `makeNullAConst`.
pub fn null_const(location: i32) -> Option<Node> {
    Some(A_Const { val: Node::Null, isnull: true, location }.into())
}

/// `makeAConst`.
pub fn a_const(value: Option<Node>, location: i32) -> Option<Node> {
    value.and_then(|v| constant(v, location))
}

/// `makeTypeCast`.
pub fn type_cast(arg: Option<Node>, name: Option<Box<TypeName>>, location: i32) -> Option<Node> {
    Some(TypeCast { arg, type_name: name, location }.into())
}

/// `makeStringConstCast`.
pub fn string_const_cast(
    value: Option<String>,
    location: i32,
    name: Option<Box<TypeName>>,
) -> Option<Node> {
    type_cast(string_const(value, location), name, -1)
}

/// `makeFuncCall`.
pub fn func_call(
    funcname: Vec<Node>,
    args: Vec<Node>,
    funcformat: CoercionForm,
    location: i32,
) -> FuncCall {
    FuncCall { funcname, args, funcformat, location, ..FuncCall::default() }
}

/// `SystemFuncName`.
pub fn system_func_name(name: impl Name) -> Vec<Node> {
    vec![string("pg_catalog"), string(name)]
}

/// `SystemTypeName`.
pub fn system_type_name(name: impl Name) -> TypeName {
    type_name_from_list(system_func_name(name))
}

/// `makeTypeName`.
pub fn type_name(name: impl Name) -> TypeName {
    type_name_from_list(vec![string(name)])
}

/// `makeTypeNameFromNameList`.
pub fn type_name_from_list(names: Vec<Node>) -> TypeName {
    TypeName { names, typemod: -1, location: -1, ..TypeName::default() }
}

/// `makeSQLValueFunction`.
pub fn sql_value_function(op: SQLValueFunctionOp, typmod: i32, location: i32) -> Option<Node> {
    Some(SQLValueFunction { op, typmod, location, ..SQLValueFunction::default() }.into())
}

/// `makeXmlExpr`.
pub fn xml_expr(
    op: XmlExprOp,
    name: Option<String>,
    named_args: Vec<Node>,
    args: Vec<Node>,
    location: i32,
) -> Option<Node> {
    Some(XmlExpr { op, name, named_args, args, location, ..XmlExpr::default() }.into())
}

fn bool_expr(boolop: BoolExprType, args: Vec<Node>, location: i32) -> Option<Node> {
    Some(BoolExpr { boolop, args, location }.into())
}

/// Makes `a AND b AND c` one node: a long list must not be a deep tree.
fn chain(op: BoolExprType, left: Option<Node>, right: Option<Node>, at: i32) -> Option<Node> {
    match left {
        Some(Node::BoolExpr(mut left)) if left.boolop == op => {
            left.args.push(elem_of(right));
            Some(Node::BoolExpr(left))
        }
        left => bool_expr(op, vec![elem_of(left), elem_of(right)], at),
    }
}

/// `makeAndExpr`.
pub fn and_expr(left: Option<Node>, right: Option<Node>, location: i32) -> Option<Node> {
    chain(BoolExprType::AndExpr, left, right, location)
}

/// `makeOrExpr`.
pub fn or_expr(left: Option<Node>, right: Option<Node>, location: i32) -> Option<Node> {
    chain(BoolExprType::OrExpr, left, right, location)
}

/// `makeNotExpr`.
pub fn not_expr(arg: Option<Node>, location: i32) -> Option<Node> {
    bool_expr(BoolExprType::NotExpr, vec![elem_of(arg)], location)
}

/// `makeRoleSpec`.
pub fn role_spec(roletype: RoleSpecType, location: i32) -> RoleSpec {
    RoleSpec { roletype, location, ..RoleSpec::default() }
}

/// `makeRangeVar`.
pub fn range_var(schemaname: Option<String>, relname: Option<String>, location: i32) -> RangeVar {
    RangeVar {
        schemaname,
        relname,
        inh: true,
        relpersistence: RELPERSISTENCE_PERMANENT,
        location,
        ..RangeVar::default()
    }
}

/// `makeRecursiveViewSelect`.
pub fn recursive_view_select(
    relname: Option<String>,
    aliases: Vec<Node>,
    query: Option<Node>,
) -> Option<Node> {
    let target = |name: &Node| {
        let column = ColumnRef { fields: vec![name.clone()], location: -1 };
        ResTarget { val: Some(column.into()), location: -1, ..ResTarget::default() }.into()
    };
    let target_list = aliases.iter().map(target).collect();
    let cte = CommonTableExpr {
        ctename: relname.clone(),
        aliascolnames: aliases,
        ctequery: query,
        location: -1,
        ..CommonTableExpr::default()
    };
    let with = WithClause { ctes: vec![cte.into()], recursive: true, location: -1 };
    let select = SelectStmt {
        with_clause: Some(Box::new(with)),
        target_list,
        from_clause: vec![range_var(None, relname, -1).into()],
        ..SelectStmt::default()
    };
    Some(select.into())
}

/// `makeJsonFormat`.
pub fn json_format(kind: JsonFormatType, encoding: JsonEncoding, location: i32) -> JsonFormat {
    JsonFormat { format_type: kind, encoding, location }
}

/// `makeJsonTablePathSpec`.
pub fn json_table_path_spec(
    path: Option<String>,
    name: Option<String>,
    location: i32,
    name_location: i32,
) -> JsonTablePathSpec {
    JsonTablePathSpec { string: string_const(path, location), name, name_location, location }
}

/// `makeJsonIsPredicate`.
pub fn json_is_predicate(
    expr: Option<Node>,
    format: Option<Box<JsonFormat>>,
    item_type: JsonValueType,
    unique_keys: bool,
    expr_base_type: Oid,
    location: i32,
) -> Option<Node> {
    Some(JsonIsPredicate { expr, format, item_type, unique_keys, expr_base_type, location }.into())
}

/// `makeJsonBehavior`.
pub fn json_behavior(btype: JsonBehaviorType, expr: Option<Node>, location: i32) -> JsonBehavior {
    JsonBehavior { btype, expr, location, ..JsonBehavior::default() }
}

/// `makeJsonKeyValue`.
pub fn json_key_value(key: Option<Node>, value: Option<Node>) -> SqlResult<Option<Node>> {
    Ok(Some(JsonKeyValue { key, value: cast_opt(value)? }.into()))
}

/// `makeJsonValueExpr`.
pub fn json_value_expr(
    raw_expr: Option<Node>,
    formatted_expr: Option<Node>,
    format: Option<Box<JsonFormat>>,
) -> JsonValueExpr {
    JsonValueExpr { raw_expr, formatted_expr, format }
}

/// `makeGroupingSet`.
pub fn grouping_set(kind: GroupingSetKind, content: Vec<Node>, location: i32) -> GroupingSet {
    GroupingSet { kind, content, location }
}

/// `makeVacuumRelation`.
pub fn vacuum_relation(
    relation: Option<Box<RangeVar>>,
    oid: Oid,
    va_cols: Vec<Node>,
) -> VacuumRelation {
    VacuumRelation { relation, oid, va_cols }
}

/// `makeAArrayExpr`.
pub fn a_array_expr(elements: Vec<Node>, location: i32, end: i32) -> Option<Node> {
    Some(A_ArrayExpr { elements, list_start: location, list_end: end, location }.into())
}

/// `makeSetOp`.
pub fn set_op(
    op: SetOperation,
    all: bool,
    left: Option<Node>,
    right: Option<Node>,
) -> SqlResult<Option<Node>> {
    let (larg, rarg) = (cast_opt(left)?, cast_opt(right)?);
    Ok(Some(SelectStmt { op, all, larg, rarg, ..SelectStmt::default() }.into()))
}

/// `makeAlias`.
pub fn alias(name: impl Name, colnames: Vec<Node>) -> Alias {
    Alias { aliasname: name.name(), colnames }
}

/// `makeRawStmt`.
pub fn raw_stmt(stmt: Option<Node>, location: i32) -> RawStmt {
    RawStmt { stmt, stmt_location: location, stmt_len: 0 }
}

/// `updateRawStmtEnd`.
pub fn end_raw_stmt(node: &mut Node, end: i32) {
    if let Node::RawStmt(stmt) = node
        && stmt.stmt_len == 0
    {
        stmt.stmt_len = end - stmt.stmt_location;
    }
}

/// `doNegateFloat`.
pub fn negate_float(value: Option<String>) -> Option<String> {
    let value = value.unwrap_or_default();
    let digits = value.strip_prefix('+').unwrap_or(&value);
    Some(digits.strip_prefix('-').map_or_else(|| format!("-{digits}"), str::to_owned))
}

/// `doNegate`.
pub fn do_negate(node: Option<Node>, location: i32) -> Option<Node> {
    let mut node = node;
    if let Some(Node::A_Const(c)) = &mut node {
        c.location = location;
        match &mut c.val {
            Node::Integer(n) => {
                *n = n.wrapping_neg();
                return node;
            }
            Node::Float(text) => {
                *text = negate_float(Some(std::mem::take(text))).unwrap_or_default();
                return node;
            }
            _ => {}
        }
    }
    Some(simple_a_expr(A_Expr_Kind::AexprOp, "-", None, node, location).into())
}

/// `extractArgTypes`.
pub fn extract_arg_types(list: Vec<Node>) -> Vec<Node> {
    use FunctionParameterMode::{FuncParamOut, FuncParamTable};
    list.into_iter()
        .filter_map(|n| FunctionParameter::try_from(n).ok())
        .filter(|p| !matches!(p.mode, FuncParamOut | FuncParamTable))
        .map(|p| elem(p.arg_type))
        .collect()
}

/// `extractAggrArgTypes`.
pub fn extract_aggr_arg_types(list: Vec<Node>) -> Vec<Node> {
    extract_arg_types(node_list(first(&list)))
}

/// `TableFuncTypeName`.
pub fn table_func_type_name(columns: &[Node]) -> TypeName {
    let name = match columns {
        [Node::FunctionParameter(p)] => p.arg_type.as_deref().cloned(),
        _ => None,
    };
    TypeName { setof: true, ..name.unwrap_or_else(|| system_type_name("record")) }
}

/// A join with what it is on: columns with maybe an alias, or a condition.
pub fn join_expr(
    jointype: JoinType,
    larg: Option<Node>,
    rarg: Option<Node>,
    qual: Option<Node>,
) -> SqlResult<JoinExpr> {
    let mut n = JoinExpr { jointype, larg, rarg, ..JoinExpr::default() };
    match qual {
        Some(Node::List(list)) => {
            n.using_clause = node_list(first(&list));
            n.join_using_alias = cast_opt(nth(&list, 1))?;
        }
        qual => n.quals = qual,
    }
    Ok(n)
}

/// The targets of `(a, b) = source`.
pub fn multi_assign(targets: Vec<Node>, source: &Option<Node>) -> SqlResult<Vec<Node>> {
    let ncolumns = targets.len() as i32;
    let targets = targets.into_iter().zip(1..).map(|(target, colno)| {
        let target: ResTarget = cast(Some(target))?;
        let val = MultiAssignRef { source: source.clone(), colno, ncolumns };
        Ok(ResTarget { val: Some(val.into()), ..target }.into())
    });
    targets.collect()
}
