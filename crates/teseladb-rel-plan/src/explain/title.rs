//! The names of the nodes. Translated from `ExplainNode` of commands/explain.c of the reference (see NOTICE).

use std::borrow::Cow;

use teseladb_rel_nodes::{AggSplit, AggStrategy, CmdType, Node, SetOpStrategy};

/// What runs a part of a plan by columns (035 FR-009).
const BY_COLUMNS: &str = "Columns";

/// What a node is called.
pub(super) struct Title {
    /// In the lines for people.
    pub text: Cow<'static, str>,
    /// In the formats for programs.
    pub name: &'static str,
    pub strategy: Option<&'static str>,
    pub partial: Option<&'static str>,
    pub operation: Option<&'static str>,
    pub provider: Option<&'static str>,
}

impl Title {
    fn of(name: &'static str) -> Title {
        Title {
            text: name.into(),
            name,
            strategy: None,
            partial: None,
            operation: None,
            provider: None,
        }
    }
}

/// The name of an operation that changes rows.
pub(super) fn operation(of: CmdType) -> Option<&'static str> {
    match of {
        CmdType::CmdSelect => Some("Select"),
        CmdType::CmdInsert => Some("Insert"),
        CmdType::CmdUpdate => Some("Update"),
        CmdType::CmdDelete => Some("Delete"),
        CmdType::CmdMerge => Some("Merge"),
        _ => None,
    }
}

fn aggregate(strategy: AggStrategy, split: AggSplit) -> Title {
    let (text, strategy) = match strategy {
        AggStrategy::AggPlain => ("Aggregate", "Plain"),
        AggStrategy::AggSorted => ("GroupAggregate", "Sorted"),
        AggStrategy::AggHashed => ("HashAggregate", "Hashed"),
        AggStrategy::AggMixed => ("MixedAggregate", "Mixed"),
    };
    let (text, partial) = match split {
        AggSplit::AggsplitInitialSerial => (format!("Partial {text}").into(), "Partial"),
        AggSplit::AggsplitFinalDeserial => (format!("Finalize {text}").into(), "Finalize"),
        AggSplit::AggsplitSimple => (text.into(), "Simple"),
    };
    Title { text, strategy: Some(strategy), partial: Some(partial), ..Title::of("Aggregate") }
}

/// What a node is called.
pub(super) fn title(node: &Node) -> Title {
    Title::of(match node {
        Node::ResultPlan(_) => "Result",
        Node::ProjectSet(_) => "ProjectSet",
        Node::ModifyTable(n) => {
            let operation = operation(n.operation);
            let text = operation.unwrap_or("???").into();
            return Title { text, operation, ..Title::of("ModifyTable") };
        }
        Node::Append(_) => "Append",
        Node::MergeAppend(_) => "Merge Append",
        Node::RecursiveUnion(_) => "Recursive Union",
        Node::BitmapAnd(_) => "BitmapAnd",
        Node::BitmapOr(_) => "BitmapOr",
        Node::NestLoop(_) => "Nested Loop",
        Node::MergeJoin(_) => {
            return Title { text: "Merge".into(), ..Title::of("Merge Join") };
        }
        Node::HashJoin(_) => return Title { text: "Hash".into(), ..Title::of("Hash Join") },
        Node::LookupJoin(_) => return Title { text: "Lookup".into(), ..Title::of("Lookup Join") },
        Node::Exchange(_) => "Exchange",
        Node::SeqScan(_) => "Seq Scan",
        Node::RemoteScan(_) => "Remote Scan",
        Node::SampleScan(_) => "Sample Scan",
        Node::Gather(_) => "Gather",
        Node::GatherMerge(_) => "Gather Merge",
        Node::IndexScan(_) => "Index Scan",
        Node::IndexOnlyScan(_) => "Index Only Scan",
        Node::BitmapIndexScan(_) => "Bitmap Index Scan",
        Node::BitmapHeapScan(_) => "Bitmap Heap Scan",
        Node::TidScan(_) => "Tid Scan",
        Node::TidRangeScan(_) => "Tid Range Scan",
        Node::SubqueryScan(_) => "Subquery Scan",
        Node::FunctionScan(_) => "Function Scan",
        Node::TableFuncScan(_) => "Table Function Scan",
        Node::ValuesScan(_) => "Values Scan",
        Node::CteScan(_) => "CTE Scan",
        Node::NamedTuplestoreScan(_) => "Named Tuplestore Scan",
        Node::WorkTableScan(_) => "WorkTable Scan",
        Node::ForeignScan(n) => {
            let operation = operation(n.operation).filter(|_| n.operation != CmdType::CmdMerge);
            let text = match (n.operation, operation) {
                (CmdType::CmdSelect, _) => "Foreign Scan".into(),
                (_, Some(operation)) => format!("Foreign {operation}").into(),
                (_, None) => "???".into(),
            };
            return Title { text, operation, ..Title::of("Foreign Scan") };
        }
        Node::CustomScan(_) => {
            let text = format!("Custom Scan ({BY_COLUMNS})").into();
            return Title { text, provider: Some(BY_COLUMNS), ..Title::of("Custom Scan") };
        }
        Node::Material(_) => "Materialize",
        Node::Memoize(_) => "Memoize",
        Node::Sort(_) => "Sort",
        Node::IncrementalSort(_) => "Incremental Sort",
        Node::Group(_) => "Group",
        Node::Agg(n) => return aggregate(n.aggstrategy, n.aggsplit),
        Node::WindowAgg(_) => "WindowAgg",
        Node::Unique(_) => "Unique",
        Node::SetOp(n) => {
            let (text, strategy) = match n.strategy {
                SetOpStrategy::SetopSorted => ("SetOp", "Sorted"),
                SetOpStrategy::SetopHashed => ("HashSetOp", "Hashed"),
            };
            let text = text.into();
            return Title { text, strategy: Some(strategy), ..Title::of("SetOp") };
        }
        Node::LockRows(_) => "LockRows",
        Node::Limit(_) => "Limit",
        Node::Hash(_) => "Hash",
        _ => "???",
    })
}
