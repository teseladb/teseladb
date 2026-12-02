// Licensed to the Apache Software Foundation (ASF) under one
// or more contributor license agreements.  See the NOTICE file
// distributed with this work for additional information
// regarding copyright ownership.  The ASF licenses this file
// to you under the Apache License, Version 2.0 (the
// "License"); you may not use this file except in compliance
// with the License.  You may obtain a copy of the License at
//
//   http://www.apache.org/licenses/LICENSE-2.0
//
// Unless required by applicable law or agreed to in writing,
// software distributed under the License is distributed on an
// "AS IS" BASIS, WITHOUT WARRANTIES OR CONDITIONS OF ANY
// KIND, either express or implied.  See the License for the
// specific language governing permissions and limitations
// under the License.

//! Utilities to traverse against various parquet type.

use crate::format::basic::{ConvertedType, Repetition};
use crate::format::errors::ParquetError::General;
use crate::format::errors::Result;
use crate::format::schema::types::{Type, TypePtr};

/// A utility trait to help user to traverse against parquet type.
pub trait TypeVisitor<R, C> {
    /// Called when a primitive type hit.
    fn visit_primitive(&mut self, primitive_type: TypePtr, context: C) -> Result<R>;

    /// Default implementation when visiting a list.
    ///
    /// It checks list type definition and calls [`Self::visit_list_with_item`] with extracted
    /// item type.
    ///
    /// To fully understand this algorithm, please refer to
    /// [parquet doc](https://github.com/apache/parquet-format/blob/master/LogicalTypes.md).
    ///
    /// For example, a standard list type looks like:
    ///
    /// ```text
    /// required/optional group my_list (LIST) {
    //    repeated group list {
    //      required/optional binary element (UTF8);
    //    }
    //  }
    /// ```
    ///
    /// In such a case, [`Self::visit_list_with_item`] will be called with `my_list` as the list
    /// type, and `element` as the `item_type`
    fn visit_list(&mut self, list_type: TypePtr, context: C) -> Result<R> {
        match list_type.as_ref() {
            Type::PrimitiveType { .. } => {
                panic!("{list_type:?} is a list type and must be a group type")
            }
            Type::GroupType { basic_info: _, fields } if fields.len() == 1 => {
                let list_item = fields.first().unwrap();

                match list_item.as_ref() {
                    Type::PrimitiveType { .. } => {
                        if list_item.get_basic_info().repetition() == Repetition::REPEATED {
                            self.visit_list_with_item(list_type.clone(), list_item.clone(), context)
                        } else {
                            Err(General(
                                "Primitive element type of list must be repeated.".to_string(),
                            ))
                        }
                    }
                    Type::GroupType { basic_info: _, fields } => {
                        if fields.len() == 1
                            && list_item.name() != "array"
                            && list_item.name() != format!("{}_tuple", list_type.name())
                        {
                            self.visit_list_with_item(
                                list_type.clone(),
                                fields.first().unwrap().clone(),
                                context,
                            )
                        } else {
                            self.visit_list_with_item(list_type.clone(), list_item.clone(), context)
                        }
                    }
                }
            }
            Type::GroupType { .. } => {
                Err(General("Group element type of list can only contain one field.".to_string()))
            }
        }
    }

    /// Called when a struct type hit.
    fn visit_struct(&mut self, struct_type: TypePtr, context: C) -> Result<R>;

    /// Called when a map type hit.
    fn visit_map(&mut self, map_type: TypePtr, context: C) -> Result<R>;

    /// A utility method which detects input type and calls corresponding method.
    fn dispatch(&mut self, cur_type: TypePtr, context: C) -> Result<R> {
        if cur_type.is_primitive() {
            self.visit_primitive(cur_type, context)
        } else {
            match cur_type.get_basic_info().converted_type() {
                ConvertedType::LIST => self.visit_list(cur_type, context),
                ConvertedType::MAP | ConvertedType::MAP_KEY_VALUE => {
                    self.visit_map(cur_type, context)
                }
                _ => self.visit_struct(cur_type, context),
            }
        }
    }

    /// Called by `visit_list`.
    fn visit_list_with_item(
        &mut self,
        list_type: TypePtr,
        item_type: TypePtr,
        context: C,
    ) -> Result<R>;
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use super::TypeVisitor;
    use crate::format::basic::Type as PhysicalType;
    use crate::format::errors::Result;
    use crate::format::schema::parser::parse_message_type;
    use crate::format::schema::types::TypePtr;
    use std::rc::Rc;

    struct TestVisitorContext {}
    struct TestVisitor {
        primitive_visited: bool,
        struct_visited: bool,
        list_visited: bool,
        root_type: TypePtr,
    }

    impl TypeVisitor<bool, TestVisitorContext> for TestVisitor {
        fn visit_primitive(
            &mut self,
            primitive_type: TypePtr,
            _context: TestVisitorContext,
        ) -> Result<bool> {
            assert_eq!(
                self.get_field_by_name(primitive_type.name()).as_ref(),
                primitive_type.as_ref()
            );
            self.primitive_visited = true;
            Ok(true)
        }

        fn visit_struct(
            &mut self,
            struct_type: TypePtr,
            _context: TestVisitorContext,
        ) -> Result<bool> {
            assert_eq!(self.get_field_by_name(struct_type.name()).as_ref(), struct_type.as_ref());
            self.struct_visited = true;
            Ok(true)
        }

        fn visit_map(&mut self, _map_type: TypePtr, _context: TestVisitorContext) -> Result<bool> {
            unreachable!("the test schema has no map")
        }

        fn visit_list_with_item(
            &mut self,
            list_type: TypePtr,
            item_type: TypePtr,
            _context: TestVisitorContext,
        ) -> Result<bool> {
            assert_eq!(self.get_field_by_name(list_type.name()).as_ref(), list_type.as_ref());
            assert_eq!("element", item_type.name());
            assert_eq!(PhysicalType::INT32, item_type.get_physical_type());
            self.list_visited = true;
            Ok(true)
        }
    }

    impl TestVisitor {
        fn new(root: TypePtr) -> Self {
            Self {
                primitive_visited: false,
                struct_visited: false,
                list_visited: false,
                root_type: root,
            }
        }

        fn get_field_by_name(&self, name: &str) -> TypePtr {
            self.root_type.get_fields().iter().find(|t| t.name() == name).cloned().unwrap()
        }
    }

    #[test]
    fn test_visitor() {
        let message_type = "
          message spark_schema {
            REQUIRED INT32 a;
            OPTIONAL group inner_schema {
              REQUIRED INT32 b;
              REQUIRED DOUBLE c;
            }

            OPTIONAL group e (LIST) {
              REPEATED group list {
                REQUIRED INT32 element;
              }
            }
        ";

        let parquet_type = Rc::new(parse_message_type(message_type).unwrap());

        let mut visitor = TestVisitor::new(parquet_type.clone());
        for f in parquet_type.get_fields() {
            let c = TestVisitorContext {};
            assert!(visitor.dispatch(f.clone(), c).unwrap());
        }

        assert!(visitor.struct_visited);
        assert!(visitor.primitive_visited);
        assert!(visitor.list_visited);
    }
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod edge_tests {
    use super::TypeVisitor;
    use crate::format::errors::Result;
    use crate::format::schema::parser::parse_message_type;
    use crate::format::schema::types::TypePtr;
    use std::rc::Rc;

    /// Answers the name of the item a list is visited with.
    struct ItemName;

    impl TypeVisitor<String, ()> for ItemName {
        fn visit_primitive(&mut self, t: TypePtr, _: ()) -> Result<String> {
            Ok(t.name().to_string())
        }

        fn visit_struct(&mut self, t: TypePtr, _: ()) -> Result<String> {
            Ok(t.name().to_string())
        }

        fn visit_map(&mut self, t: TypePtr, _: ()) -> Result<String> {
            Ok(t.name().to_string())
        }

        fn visit_list_with_item(&mut self, _list: TypePtr, item: TypePtr, _: ()) -> Result<String> {
            Ok(item.name().to_string())
        }
    }

    fn item_of(list: &str) -> std::result::Result<String, String> {
        let root = Rc::new(parse_message_type(&format!("message m {{ {list} }}")).unwrap());
        ItemName.dispatch(root.get_fields()[0].clone(), ()).map_err(|e| e.to_string())
    }

    #[test]
    fn list_items_follow_the_backward_compatibility_rules() {
        assert_eq!(
            item_of("optional group l (LIST) { repeated int32 element; }"),
            Ok("element".into())
        );
        let err = item_of("optional group l (LIST) { optional int32 element; }").unwrap_err();
        assert!(err.contains("Primitive element type of list must be repeated"), "{err}");
        assert_eq!(
            item_of("optional group l (LIST) { repeated group array { required int32 x; } }"),
            Ok("array".into())
        );
        assert_eq!(
            item_of("optional group l (LIST) { repeated group l_tuple { required int32 x; } }"),
            Ok("l_tuple".into())
        );
        assert_eq!(
            item_of(
                "optional group l (LIST) { repeated group list { required int32 a; required int32 b; } }"
            ),
            Ok("list".into())
        );
        let err = item_of(
            "optional group l (LIST) { repeated group a { required int32 x; } repeated group b { required int32 y; } }",
        )
        .unwrap_err();
        assert!(err.contains("can only contain one field"), "{err}");
    }
}
