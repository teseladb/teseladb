// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: See the NOTICE file distributed with this work for additional information regarding copyright ownership
// SPDX-FileContributor: Licensed to the Apache Software Foundation (ASF) under one or more contributor license agreements

//! FunctionRegistry trait

use crate::common::HashSet;
use crate::common::error::{_not_impl_err as not_impl_err, _plan_error as plan_error};
use crate::common::{HashMap, Result};
use crate::expr::expr_rewriter::FunctionRewrite;
use crate::expr::higher_order_function::HigherOrderUDF;
use crate::expr::planner::ExprPlanner;
use crate::expr::{AggregateUDF, ScalarUDF, WindowUDF};
use std::rc::Rc;

/// A registry knows how to build logical expressions out of user-defined function' names
pub trait FunctionRegistry {
    /// Returns names of all available scalar user defined functions.
    fn udfs(&self) -> HashSet<String>;

    /// Returns names of all available higher order user defined functions.
    fn higher_order_function_names(&self) -> HashSet<String>;

    /// Returns names of all available aggregate user defined functions.
    fn udafs(&self) -> HashSet<String>;

    /// Returns names of all available window user defined functions.
    fn udwfs(&self) -> HashSet<String>;

    /// Returns a reference to the user defined scalar function (udf) named
    /// `name`.
    fn udf(&self, name: &str) -> Result<Rc<ScalarUDF>>;

    /// Returns a reference to the user defined higher order function named
    /// `name`.
    fn higher_order_function(&self, name: &str) -> Result<Rc<HigherOrderUDF>>;

    /// Returns a reference to the user defined aggregate function (udaf) named
    /// `name`.
    fn udaf(&self, name: &str) -> Result<Rc<AggregateUDF>>;

    /// Returns a reference to the user defined window function (udwf) named
    /// `name`.
    fn udwf(&self, name: &str) -> Result<Rc<WindowUDF>>;

    /// Registers a new [`ScalarUDF`], returning any previously registered
    /// implementation.
    ///
    /// Returns an error (the default) if the function can not be registered,
    /// for example if the registry is read only.
    fn register_udf(&mut self, _udf: Rc<ScalarUDF>) -> Result<Option<Rc<ScalarUDF>>> {
        not_impl_err!("Registering ScalarUDF")
    }
    /// Registers a new [`HigherOrderUDF`], returning any previously registered
    /// implementation.
    ///
    /// Returns an error (the default) if the function can not be registered,
    /// for example if the registry is read only.
    fn register_higher_order_function(
        &mut self,
        _function: Rc<HigherOrderUDF>,
    ) -> Result<Option<Rc<HigherOrderUDF>>> {
        not_impl_err!("Registering HigherOrderUDF")
    }
    /// Registers a new [`AggregateUDF`], returning any previously registered
    /// implementation.
    ///
    /// Returns an error (the default) if the function can not be registered,
    /// for example if the registry is read only.
    fn register_udaf(&mut self, _udaf: Rc<AggregateUDF>) -> Result<Option<Rc<AggregateUDF>>> {
        not_impl_err!("Registering AggregateUDF")
    }
    /// Registers a new [`WindowUDF`], returning any previously registered
    /// implementation.
    ///
    /// Returns an error (the default) if the function can not be registered,
    /// for example if the registry is read only.
    fn register_udwf(&mut self, _udaf: Rc<WindowUDF>) -> Result<Option<Rc<WindowUDF>>> {
        not_impl_err!("Registering WindowUDF")
    }

    /// Deregisters a [`ScalarUDF`], returning the implementation that was
    /// deregistered.
    ///
    /// Returns an error (the default) if the function can not be deregistered,
    /// for example if the registry is read only.
    fn deregister_udf(&mut self, _name: &str) -> Result<Option<Rc<ScalarUDF>>> {
        not_impl_err!("Deregistering ScalarUDF")
    }

    /// Deregisters a [`HigherOrderUDF`], returning the implementation that was
    /// deregistered.
    ///
    /// Returns an error (the default) if the function can not be deregistered,
    /// for example if the registry is read only.
    fn deregister_higher_order_function(
        &mut self,
        _name: &str,
    ) -> Result<Option<Rc<HigherOrderUDF>>> {
        not_impl_err!("Deregistering HigherOrderUDF")
    }

    /// Deregisters a [`AggregateUDF`], returning the implementation that was
    /// deregistered.
    ///
    /// Returns an error (the default) if the function can not be deregistered,
    /// for example if the registry is read only.
    fn deregister_udaf(&mut self, _name: &str) -> Result<Option<Rc<AggregateUDF>>> {
        not_impl_err!("Deregistering AggregateUDF")
    }

    /// Deregisters a [`WindowUDF`], returning the implementation that was
    /// deregistered.
    ///
    /// Returns an error (the default) if the function can not be deregistered,
    /// for example if the registry is read only.
    fn deregister_udwf(&mut self, _name: &str) -> Result<Option<Rc<WindowUDF>>> {
        not_impl_err!("Deregistering WindowUDF")
    }

    /// Registers a new [`FunctionRewrite`] with the registry.
    ///
    /// `FunctionRewrite` rules are used to rewrite certain / operators in the
    /// logical plan to function calls.  For example `a || b` might be written to
    /// `array_concat(a, b)`.
    ///
    /// This allows the behavior of operators to be customized by the user.
    fn register_function_rewrite(&mut self, _rewrite: Rc<dyn FunctionRewrite>) -> Result<()> {
        not_impl_err!("Registering FunctionRewrite")
    }

    /// Set of all registered [`ExprPlanner`]s
    fn expr_planners(&self) -> Vec<Rc<dyn ExprPlanner>>;

    /// Registers a new [`ExprPlanner`] with the registry.
    fn register_expr_planner(&mut self, _expr_planner: Rc<dyn ExprPlanner>) -> Result<()> {
        not_impl_err!("Registering ExprPlanner")
    }
}

/// A  [`FunctionRegistry`] that uses in memory [`HashMap`]s
#[derive(Default, Debug)]
pub struct MemoryFunctionRegistry {
    /// Scalar Functions
    udfs: HashMap<String, Rc<ScalarUDF>>,
    /// Aggregate Functions
    udafs: HashMap<String, Rc<AggregateUDF>>,
    /// Window Functions
    udwfs: HashMap<String, Rc<WindowUDF>>,
    /// Higher Order Functions
    higher_order_functions: HashMap<String, Rc<HigherOrderUDF>>,
}

impl MemoryFunctionRegistry {
    /// A registry with no function.
    pub fn new() -> Self {
        Self::default()
    }
}

impl FunctionRegistry for MemoryFunctionRegistry {
    fn udfs(&self) -> HashSet<String> {
        self.udfs.keys().cloned().collect()
    }

    fn udf(&self, name: &str) -> Result<Rc<ScalarUDF>> {
        self.udfs.get(name).cloned().ok_or_else(|| plan_error!("Function {name} not found"))
    }

    fn higher_order_function(&self, name: &str) -> Result<Rc<HigherOrderUDF>> {
        self.higher_order_functions
            .get(name)
            .cloned()
            .ok_or_else(|| plan_error!("Higher Order Function {name} not found"))
    }

    fn udaf(&self, name: &str) -> Result<Rc<AggregateUDF>> {
        self.udafs
            .get(name)
            .cloned()
            .ok_or_else(|| plan_error!("Aggregate Function {name} not found"))
    }

    fn udwf(&self, name: &str) -> Result<Rc<WindowUDF>> {
        self.udwfs.get(name).cloned().ok_or_else(|| plan_error!("Window Function {name} not found"))
    }

    fn register_udf(&mut self, udf: Rc<ScalarUDF>) -> Result<Option<Rc<ScalarUDF>>> {
        Ok(self.udfs.insert(udf.name().to_string(), udf))
    }
    fn register_higher_order_function(
        &mut self,
        function: Rc<HigherOrderUDF>,
    ) -> Result<Option<Rc<HigherOrderUDF>>> {
        Ok(self.higher_order_functions.insert(function.name().into(), function))
    }
    fn register_udaf(&mut self, udaf: Rc<AggregateUDF>) -> Result<Option<Rc<AggregateUDF>>> {
        Ok(self.udafs.insert(udaf.name().into(), udaf))
    }
    fn register_udwf(&mut self, udaf: Rc<WindowUDF>) -> Result<Option<Rc<WindowUDF>>> {
        Ok(self.udwfs.insert(udaf.name().into(), udaf))
    }

    fn expr_planners(&self) -> Vec<Rc<dyn ExprPlanner>> {
        vec![]
    }

    fn higher_order_function_names(&self) -> HashSet<String> {
        self.higher_order_functions.keys().cloned().collect()
    }

    fn udafs(&self) -> HashSet<String> {
        self.udafs.keys().cloned().collect()
    }

    fn udwfs(&self) -> HashSet<String> {
        self.udwfs.keys().cloned().collect()
    }
}
