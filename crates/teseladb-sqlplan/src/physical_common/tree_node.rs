// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: See the NOTICE file distributed with this work for additional information regarding copyright ownership
// SPDX-FileContributor: Licensed to the Apache Software Foundation (ASF) under one or more contributor license agreements

//! This module provides common traits for visiting or rewriting tree nodes easily.

use std::fmt::{self, Display, Formatter};
use std::rc::Rc;

use crate::physical_common::physical_expr::{PhysicalExpr, with_new_children_if_necessary};

use crate::common::Result;
use crate::common::tree_node::{ConcreteTreeNode, DynTreeNode};

impl DynTreeNode for dyn PhysicalExpr {
    fn arc_children(&self) -> Vec<&Rc<Self>> {
        self.children()
    }

    fn with_new_arc_children(
        &self,
        arc_self: Rc<Self>,
        new_children: Vec<Rc<Self>>,
    ) -> Result<Rc<Self>> {
        with_new_children_if_necessary(arc_self, new_children)
    }
}

/// A node object encapsulating a [`PhysicalExpr`] node with a payload. Since there are
/// two ways to access child plans—directly from the plan  and through child nodes—it's
/// recommended to perform mutable operations via [`Self::update_expr_from_children`].
#[derive(Debug)]
pub struct ExprContext<T: Sized> {
    /// The physical expression associated with this context.
    pub expr: Rc<dyn PhysicalExpr>,
    /// Custom data payload of the node.
    pub data: T,
    /// Child contexts of this node.
    pub children: Vec<Self>,
}

impl<T> ExprContext<T> {
    /// A node with its expression, its data and its children.
    pub fn new(expr: Rc<dyn PhysicalExpr>, data: T, children: Vec<Self>) -> Self {
        Self { expr, data, children }
    }

    /// The node with its expression rebuilt from the expressions of its children.
    pub fn update_expr_from_children(mut self) -> Result<Self> {
        let children_expr = self.children.iter().map(|c| Rc::clone(&c.expr)).collect();
        self.expr = with_new_children_if_necessary(self.expr, children_expr)?;
        Ok(self)
    }
}

impl<T: Default> ExprContext<T> {
    /// A node for an expression and one for each of its children, each with the default data.
    pub fn new_default(plan: Rc<dyn PhysicalExpr>) -> Self {
        let children = plan.children().into_iter().cloned().map(Self::new_default).collect();
        Self::new(plan, Default::default(), children)
    }
}

impl<T: Display> Display for ExprContext<T> {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        write!(f, "expr: {:?}", self.expr)?;
        write!(f, "data:{}", self.data)?;
        write!(f, "")
    }
}

impl<T> ConcreteTreeNode for ExprContext<T> {
    fn children(&self) -> &[Self] {
        &self.children
    }

    fn take_children(mut self) -> (Self, Vec<Self>) {
        let children = std::mem::take(&mut self.children);
        (self, children)
    }

    fn with_new_children(mut self, children: Vec<Self>) -> Result<Self> {
        self.children = children;
        self.update_expr_from_children()
    }
}
