// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: See the NOTICE file distributed with this work for additional information regarding copyright ownership
// SPDX-FileContributor: Licensed to the Apache Software Foundation (ASF) under one or more contributor license agreements

/// Writes the function that builds the expression of a call to an aggregate function.
#[macro_export]
macro_rules! make_udaf_expr {
    ($EXPR_FN:ident, $($arg:ident)*, $DOC:expr, $AGGREGATE_UDF_FN:ident) => {
        // "fluent expr_fn" style function
        #[doc = $DOC]
        pub fn $EXPR_FN(
            $($arg: teseladb_sqlplan::expr::Expr,)*
        ) -> teseladb_sqlplan::expr::Expr {
            teseladb_sqlplan::expr::Expr::AggregateFunction(teseladb_sqlplan::expr::expr::AggregateFunction::new_udf(
                $AGGREGATE_UDF_FN(),
                vec![$($arg),*],
                false,
                None,
                vec![],
                None,
            ))
        }
    };
}

/// Writes the function that builds the expression of a call to an aggregate function and the one that gives the
/// shared instance of the function.
#[macro_export]
macro_rules! make_udaf_expr_and_func {
    ($UDAF:ty, $EXPR_FN:ident, $($arg:ident)*, $DOC:expr, $AGGREGATE_UDF_FN:ident) => {
        make_udaf_expr!($EXPR_FN, $($arg)*, $DOC, $AGGREGATE_UDF_FN);
        create_func!($UDAF, $AGGREGATE_UDF_FN);
    };
    ($UDAF:ty, $EXPR_FN:ident, $DOC:expr, $AGGREGATE_UDF_FN:ident) => {
        // "fluent expr_fn" style function
        #[doc = $DOC]
        pub fn $EXPR_FN(
            args: Vec<teseladb_sqlplan::expr::Expr>,
        ) -> teseladb_sqlplan::expr::Expr {
            teseladb_sqlplan::expr::Expr::AggregateFunction(teseladb_sqlplan::expr::expr::AggregateFunction::new_udf(
                $AGGREGATE_UDF_FN(),
                args,
                false,
                None,
                vec![],
                None,
            ))
        }

        create_func!($UDAF, $AGGREGATE_UDF_FN);
    };
}

/// Writes the function that gives the shared instance of an aggregate function for this thread.
#[macro_export]
macro_rules! create_func {
    ($UDAF:ty, $AGGREGATE_UDF_FN:ident) => {
        create_func!($UDAF, $AGGREGATE_UDF_FN, <$UDAF>::default());
    };
    ($UDAF:ty, $AGGREGATE_UDF_FN:ident, $CREATE:expr) => {
            #[doc = concat!("AggregateFunction that returns a [`AggregateUDF`](teseladb_sqlplan::expr::AggregateUDF) for [`", stringify!($UDAF), "`]")]
            pub fn $AGGREGATE_UDF_FN() -> std::rc::Rc<teseladb_sqlplan::expr::AggregateUDF> {
                // Singleton instance of [$UDAF], ensures the UDAF is only created once
                thread_local! {
                static INSTANCE: std::rc::Rc<teseladb_sqlplan::expr::AggregateUDF> = std::rc::Rc::new(teseladb_sqlplan::expr::AggregateUDF::from($CREATE));
            }
            INSTANCE.with(std::rc::Rc::clone)
        }
    }
}
