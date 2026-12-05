// Origin: c04ae8d2887d2fe024ee6085833c33931589a122957d3cb7d3037af83c99ec8b
//! The parse of each element of the syntax, from the original's `OnnxParser`.

use super::proto::{
    AttrText, DimText, FunctionText, GraphText, ModelText, NodeText, OpsetText, TensorText,
    TypeText, ValueInfoText, code,
};
use super::{
    KeyWord, LiteralType, ParseResult, Parser, attribute_type, float32_of, primitive_type,
};
use crate::schema::AttrType;

impl Parser<'_> {
    /// A list of identifiers, some of them empty: `a, , b`, `"", b`.
    fn id_list(&mut self) -> ParseResult<Vec<String>> {
        let mut out = Vec::new();
        let (id, found) = self.optional_quotable_identifier_found()?;
        if !found {
            return Ok(out);
        }
        out.push(id);
        while self.matches(b',') {
            let (id, found) = self.optional_quotable_identifier_found()?;
            if !found {
                break;
            }
            out.push(id);
        }
        Ok(out)
    }

    /// Names, and attributes with a default value, between `open` and `close`: the attributes of a function.
    fn ids_and_attrs(&mut self, open: u8, close: u8) -> ParseResult<(Vec<String>, Vec<AttrText>)> {
        let (mut ids, mut attrs) = (Vec::new(), Vec::new());
        if !self.matches(open) {
            return Ok((ids, attrs));
        }
        loop {
            let id = self.quotable_identifier()?;
            let next = self.next_char();
            if next == b':' || next == b'=' {
                attrs.push(self.attribute_named(id)?);
            } else {
                ids.push(id);
            }
            if !self.matches(b',') {
                break;
            }
        }
        self.expect(close)?;
        Ok((ids, attrs))
    }

    fn shape(&mut self) -> ParseResult<Vec<DimText>> {
        let mut dims = Vec::new();
        loop {
            if self.matches(b'?') {
                dims.push(DimText::Unknown);
            } else if self.next_char() == b'"' {
                dims.push(DimText::Param(self.parse_string()?));
            } else {
                let id = self.optional_identifier();
                if id.is_empty() {
                    dims.push(DimText::Value(self.parse_i64()?));
                } else {
                    dims.push(DimText::Param(id));
                }
            }
            if !self.matches(b',') {
                return Ok(dims);
            }
        }
    }

    /// `float` is a scalar, `float[]` a tensor of unknown rank, `float[N, 3]` one of known rank.
    fn tensor_shape(&mut self) -> ParseResult<Option<Vec<DimText>>> {
        if self.matches(b'[') {
            if self.matches(b']') {
                return Ok(None);
            }
            let shape = self.shape()?;
            self.expect(b']')?;
            return Ok(Some(shape));
        }
        Ok(Some(Vec::new()))
    }

    /// A type: a tensor of a primitive type, or `seq(...)`, `map(key, ...)`, `optional(...)`, `sparse_tensor(...)`.
    ///
    /// # Errors
    ///
    /// Text that is not a type.
    pub fn parse_type(&mut self) -> ParseResult<TypeText> {
        let id = self.identifier()?;
        let elem = primitive_type(&id);
        if elem != 0 {
            return Ok(TypeText::Tensor { elem, shape: self.tensor_shape()? });
        }
        let out = match KeyWord::lookup(&id) {
            KeyWord::Seq => {
                self.expect(b'(')?;
                TypeText::Sequence(Box::new(self.parse_type()?))
            }
            KeyWord::Map => {
                self.expect(b'(')?;
                let key = primitive_type(&self.identifier()?);
                if key == 0 {
                    return Err(self.error("Expecting primitive type as map key type."));
                }
                self.expect(b',')?;
                TypeText::Map { key, value: Box::new(self.parse_type()?) }
            }
            KeyWord::Optional => {
                self.expect(b'(')?;
                TypeText::Optional(Box::new(self.parse_type()?))
            }
            KeyWord::SparseTensor => {
                self.expect(b'(')?;
                let elem = primitive_type(&self.identifier()?);
                if elem == 0 {
                    return Err(self.error("Unexpected type in sparse-tensor element type."));
                }
                TypeText::SparseTensor { elem, shape: self.tensor_shape()? }
            }
            _ => return Err(self.error("Unexpected type.")),
        };
        self.expect(b')')?;
        Ok(out)
    }

    fn next_is_type(&mut self) -> bool {
        let id = self.peek_identifier();
        primitive_type(&id) != 0
            || matches!(
                KeyWord::lookup(&id),
                KeyWord::Seq | KeyWord::Map | KeyWord::Optional | KeyWord::SparseTensor
            )
    }

    fn next_is_identifier(&mut self) -> bool {
        !self.peek_identifier().is_empty()
    }

    fn value_info(&mut self) -> ParseResult<ValueInfoText> {
        let ty = if self.next_is_type() { Some(self.parse_type()?) } else { None };
        Ok(ValueInfoText { name: self.quotable_identifier()?, ty })
    }

    fn value_info_list(&mut self, open: u8, close: u8) -> ParseResult<Vec<ValueInfoText>> {
        self.expect(open)?;
        let mut out = Vec::new();
        if !self.matches(close) {
            loop {
                out.push(self.value_info()?);
                if !self.matches(b',') {
                    break;
                }
            }
            self.expect(close)?;
        }
        Ok(out)
    }

    /// The inputs or outputs of a function: names, each with an optional type that goes to `value_info`.
    fn function_input_output(
        &mut self,
        value_info: &mut Vec<ValueInfoText>,
    ) -> ParseResult<Vec<String>> {
        let mut ids = Vec::new();
        self.expect(b'(')?;
        if !self.matches(b')') {
            loop {
                let ty = if self.next_is_type() { Some(self.parse_type()?) } else { None };
                let name = self.quotable_identifier()?;
                if ty.is_some() {
                    value_info.push(ValueInfoText { name: name.clone(), ty });
                }
                ids.push(name);
                if !self.matches(b',') {
                    break;
                }
            }
            self.expect(b')')?;
        }
        Ok(ids)
    }

    /// The inputs of a graph, each with an optional initial value that becomes an initializer.
    fn graph_inputs(
        &mut self,
        initializers: &mut Vec<TensorText>,
    ) -> ParseResult<Vec<ValueInfoText>> {
        let mut inputs = Vec::new();
        if self.matches(b'(') && !self.matches(b')') {
            loop {
                let vi = self.value_info()?;
                if self.matches(b'=') {
                    let mut t = self.tensor_data(vi.ty.as_ref())?;
                    t.name.clone_from(&vi.name);
                    initializers.push(t);
                }
                inputs.push(vi);
                if !self.matches(b',') {
                    break;
                }
            }
            self.expect(b')')?;
        }
        Ok(inputs)
    }

    /// The values between `<` and `>` after a graph's outputs: types of inner values, or initializers.
    fn graph_value_info(
        &mut self,
        initializers: &mut Vec<TensorText>,
    ) -> ParseResult<Vec<ValueInfoText>> {
        let mut out = Vec::new();
        if self.matches(b'<') && !self.matches(b'>') {
            loop {
                let vi = self.value_info()?;
                if self.matches(b'=') {
                    let mut t = self.tensor_data(vi.ty.as_ref())?;
                    t.name = vi.name;
                    initializers.push(t);
                } else {
                    out.push(vi);
                }
                if !self.matches(b',') {
                    break;
                }
            }
            self.expect(b'>')?;
        }
        Ok(out)
    }

    fn string_pairs(&mut self) -> ParseResult<Vec<(String, String)>> {
        let mut out = Vec::new();
        loop {
            let key = self.parse_string()?;
            self.expect(b':')?;
            out.push((key, self.parse_string()?));
            if !self.matches(b',') {
                return Ok(out);
            }
        }
    }

    /// A tensor: its type with fixed sizes, an optional name, an optional `=` and its data.
    ///
    /// # Errors
    ///
    /// Text that is not a tensor.
    pub fn parse_tensor(&mut self) -> ParseResult<TensorText> {
        let ty = self.parse_type()?;
        let name = self.optional_identifier();
        let _ = self.matches(b'=');
        let mut t = self.tensor_data(Some(&ty))?;
        t.name = name;
        Ok(t)
    }

    /// The data of a tensor of a type: `{...}` in the text or `[key: value, ...]` outside it.
    fn tensor_data(&mut self, ty: Option<&TypeText>) -> ParseResult<TensorText> {
        let Some(TypeText::Tensor { elem, shape }) = ty else {
            return Err(self.error("Error parsing TensorProto (expected a tensor type)."));
        };
        let mut t = TensorText { data_type: *elem, ..TensorText::default() };
        let Some(shape) = shape else {
            return Err(self.error("Error parsing TensorProto (expected a tensor shape)."));
        };
        for d in shape {
            let DimText::Value(v) = d else {
                return Err(
                    self.error("Error parsing TensorProto shape (expected numeric dimension).")
                );
            };
            t.dims.push(*v);
        }
        if self.matches(b'{') {
            if !self.matches(b'}') {
                loop {
                    self.tensor_element(&mut t)?;
                    if !self.matches(b',') {
                        break;
                    }
                }
                self.expect(b'}')?;
            }
        } else if self.matches(b'[') {
            t.external_data = Some(self.string_pairs()?);
            self.expect(b']')?;
        }
        Ok(t)
    }

    fn tensor_element(&mut self, t: &mut TensorText) -> ParseResult<()> {
        match t.data_type {
            code::INT64 => t.int64_data.push(self.parse_i64()?),
            code::UINT32 | code::UINT64 => t.uint64_data.push(self.parse_u64()?),
            code::FLOAT | code::COMPLEX64 => t.float_data.push(self.parse_f32()?),
            code::DOUBLE | code::COMPLEX128 => t.double_data.push(self.parse_f64()?),
            code::STRING => t.string_data.push(self.parse_string()?),
            c if c == code::INT8
                || c == code::INT16
                || c == code::INT32
                || c == code::UINT8
                || c == code::UINT16
                || c == code::FLOAT16
                || c == code::BFLOAT16
                || c == code::BOOL
                || (code::BFLOAT16 < c && c <= code::LAST) =>
            {
                let v = self.parse_i64()?;
                // The original's message builder appends its arguments after the text, `%d` and all.
                let v = i32::try_from(v).map_err(|_| {
                    self.error(format!(
                        "Mismatch between data type and value: %d, %d{}{v}",
                        t.data_type
                    ))
                })?;
                t.int32_data.push(v);
            }
            other => return Err(self.error(format!("Unhandled type: %d{other}"))),
        }
        Ok(())
    }

    /// One value of an attribute, checked against the type the text annotates, if any.
    fn single_attribute_value(
        &mut self,
        attr: &mut AttrText,
        expected: Option<AttrType>,
    ) -> ParseResult<()> {
        let next = self.next_char();
        if next.is_ascii_alphabetic() || next == b'_' {
            if self.next_is_type() {
                let ty = self.parse_type()?;
                let next = self.next_char();
                if next == b'{' || next == b'=' || self.next_is_identifier() {
                    attr.ty = Some(AttrType::Tensor);
                    let name = self.optional_quotable_identifier()?;
                    let _ = self.matches(b'=');
                    let mut t = self.tensor_data(Some(&ty))?;
                    t.name = name;
                    attr.t = Some(t);
                } else {
                    attr.ty = Some(AttrType::TypeProto);
                    attr.tp = Some(ty);
                }
            } else if self.next_is_valid_float_string() {
                let lit = self.literal()?;
                attr.ty = Some(AttrType::Float);
                attr.f = float32_of(&lit.value).unwrap_or(f32::NAN);
            } else {
                attr.ty = Some(AttrType::Graph);
                attr.g = Some(Box::new(self.parse_graph()?));
            }
        } else if self.matches(b'@') {
            attr.ref_attr_name = Some(self.quotable_identifier()?);
        } else {
            let lit = self.literal()?;
            match lit.ty {
                None => return Err(self.error("Internal error")),
                Some(LiteralType::Int) => {
                    attr.ty = Some(AttrType::Int);
                    attr.i = lit.value.parse().map_err(|_| self.error("Internal error"))?;
                }
                Some(LiteralType::Float) => {
                    attr.ty = Some(AttrType::Float);
                    attr.f = float32_of(&lit.value).ok_or_else(|| self.error("Internal error"))?;
                }
                Some(LiteralType::String) => {
                    attr.ty = Some(AttrType::String);
                    attr.s = lit.value;
                }
            }
        }
        if let Some(expected) = expected
            && Some(expected) != attr.ty
        {
            if expected == AttrType::Float && attr.ty == Some(AttrType::Int) {
                attr.ty = Some(AttrType::Float);
                attr.f = attr.i as f32;
            } else {
                return Err(self.error(format!(
                    "Mismatch between expected type {} and specified value's type{}",
                    expected.name(),
                    attr.ty.map_or("UNDEFINED", AttrType::name)
                )));
            }
        }
        Ok(())
    }

    /// An attribute: `name = value`, `name : type = value`, a list in `[...]` or a reference `@name`.
    ///
    /// # Errors
    ///
    /// Text that is not an attribute.
    pub fn parse_attribute(&mut self) -> ParseResult<AttrText> {
        let name = self.identifier()?;
        self.attribute_named(name)
    }

    fn attribute_named(&mut self, name: String) -> ParseResult<AttrText> {
        let mut attr = AttrText { name, ..AttrText::default() };
        if self.matches(b':') {
            let ty = self.identifier()?;
            attr.ty =
                Some(attribute_type(&ty).ok_or_else(|| self.error("Unexpected attribute type."))?);
        }
        self.expect(b'=')?;
        if self.next_char() != b'[' {
            let expected = attr.ty;
            self.single_attribute_value(&mut attr, expected)?;
            return Ok(attr);
        }
        self.expect(b'[')?;
        if self.next_char() == b']' {
            match attr.ty {
                None => {
                    return Err(self.error("Empty list attribute value requires type annotation."));
                }
                Some(t) if is_singleton(t) => {
                    return Err(
                        self.error("Singleton attribute value cannot be specified as a list.")
                    );
                }
                Some(_) => {}
            }
        } else {
            loop {
                let mut next = AttrText::default();
                let expected = attr.ty.map(to_singleton);
                self.single_attribute_value(&mut next, expected)?;
                match next.ty {
                    Some(AttrType::Int) => {
                        attr.ty = Some(AttrType::Ints);
                        attr.ints.push(next.i);
                    }
                    Some(AttrType::Float) => {
                        attr.ty = Some(AttrType::Floats);
                        attr.floats.push(next.f);
                    }
                    Some(AttrType::String) => {
                        attr.strings.push(next.s);
                        attr.ty = Some(AttrType::Strings);
                    }
                    _ => {}
                }
                if !self.matches(b',') {
                    break;
                }
            }
        }
        self.expect(b']')?;
        Ok(attr)
    }

    /// Attributes between `<` and `>`, or none.
    ///
    /// # Errors
    ///
    /// A malformed attribute.
    pub fn parse_attr_list(&mut self) -> ParseResult<Vec<AttrText>> {
        let mut out = Vec::new();
        if self.matches(b'<') {
            loop {
                out.push(self.parse_attribute()?);
                if !self.matches(b',') {
                    break;
                }
            }
            self.expect(b'>')?;
        }
        Ok(out)
    }

    /// A node: `[label] outputs = domain.Op:overload <attributes> (inputs)`, its attributes before or after its
    /// inputs.
    ///
    /// # Errors
    ///
    /// Text that is not a node.
    pub fn parse_node(&mut self) -> ParseResult<NodeText> {
        let mut node = NodeText::default();
        if self.matches(b'[') {
            node.name = Some(self.optional_quotable_identifier()?);
            self.expect(b']')?;
        }
        node.outputs = self.id_list()?;
        self.expect(b'=')?;
        let mut domain = String::new();
        let mut id = self.optional_identifier();
        while self.matches(b'.') {
            if !domain.is_empty() {
                domain.push('.');
            }
            domain.push_str(&id);
            id = self.identifier()?;
        }
        node.domain = domain;
        node.op_type = id;
        if self.matches(b':') {
            node.overload = self.identifier()?;
        }
        node.attributes = self.parse_attr_list()?;
        self.expect(b'(')?;
        node.inputs = self.id_list()?;
        self.expect(b')')?;
        if node.attributes.is_empty() {
            node.attributes = self.parse_attr_list()?;
        }
        Ok(node)
    }

    /// Nodes between `{` and `}`.
    ///
    /// # Errors
    ///
    /// A malformed node.
    pub fn parse_node_list(&mut self) -> ParseResult<Vec<NodeText>> {
        self.expect(b'{')?;
        let mut out = Vec::new();
        while !self.matches(b'}') {
            out.push(self.parse_node()?);
        }
        Ok(out)
    }

    /// A graph: `name (inputs) => (outputs) <inner values and initializers> { nodes }`.
    ///
    /// # Errors
    ///
    /// Text that is not a graph.
    pub fn parse_graph(&mut self) -> ParseResult<GraphText> {
        let name = self.quotable_identifier()?;
        let mut graph = GraphText { name, ..GraphText::default() };
        graph.inputs = self.graph_inputs(&mut graph.initializers)?;
        self.expect(b'=')?;
        self.expect_raw(b'>', false)?;
        graph.outputs = self.value_info_list(b'(', b')')?;
        graph.value_info = self.graph_value_info(&mut graph.initializers)?;
        graph.nodes = self.parse_node_list()?;
        Ok(graph)
    }

    fn opset_list(&mut self) -> ParseResult<Vec<OpsetText>> {
        self.expect(b'[')?;
        let mut out = Vec::new();
        if !self.matches(b']') {
            loop {
                let domain = self.parse_string()?;
                self.expect(b':')?;
                out.push(OpsetText { domain, version: self.parse_i64()? });
                if !self.matches(b',') {
                    break;
                }
            }
            self.expect(b']')?;
        }
        Ok(out)
    }

    /// A function: `<keywords> name <attributes> (inputs) => (outputs) <inner values> { nodes }`.
    ///
    /// # Errors
    ///
    /// Text that is not a function.
    pub fn parse_function(&mut self) -> ParseResult<FunctionText> {
        let mut f = FunctionText::default();
        if self.matches(b'<') {
            loop {
                let keyword = self.keyword()?;
                self.expect(b':')?;
                match keyword {
                    KeyWord::OpsetImport => f.opset_import = self.opset_list()?,
                    KeyWord::DocString => f.doc_string = self.parse_string()?,
                    KeyWord::Domain => f.domain = self.parse_string()?,
                    KeyWord::Overload => f.overload = self.parse_string()?,
                    _ => return Err(self.error("Unhandled keyword.")),
                }
                if !self.matches(b',') {
                    break;
                }
            }
            self.expect(b'>')?;
        }
        f.name = self.quotable_identifier()?;
        (f.attribute, f.attribute_proto) = self.ids_and_attrs(b'<', b'>')?;
        f.inputs = self.function_input_output(&mut f.value_info)?;
        self.expect(b'=')?;
        self.expect_raw(b'>', false)?;
        f.outputs = self.function_input_output(&mut f.value_info)?;
        if self.next_char() == b'<' {
            let inner = self.value_info_list(b'<', b'>')?;
            f.value_info.extend(inner);
        }
        f.nodes = self.parse_node_list()?;
        Ok(f)
    }

    /// A model: `<keywords> graph` followed by its functions.
    ///
    /// # Errors
    ///
    /// Text that is not a model.
    pub fn parse_model(&mut self) -> ParseResult<ModelText> {
        let mut m = ModelText::default();
        if self.matches(b'<') {
            loop {
                let keyword = self.keyword()?;
                self.expect(b':')?;
                match keyword {
                    KeyWord::IrVersion => m.ir_version = self.parse_i64()?,
                    KeyWord::OpsetImport => m.opset_import = self.opset_list()?,
                    KeyWord::ProducerName => m.producer_name = self.parse_string()?,
                    KeyWord::ProducerVersion => m.producer_version = self.parse_string()?,
                    KeyWord::Domain => m.domain = self.parse_string()?,
                    KeyWord::ModelVersion => m.model_version = self.parse_i64()?,
                    KeyWord::DocString => m.doc_string = self.parse_string()?,
                    KeyWord::MetadataProps => {
                        self.expect(b'[')?;
                        if !self.matches(b']') {
                            m.metadata_props = self.string_pairs()?;
                            self.expect(b']')?;
                        }
                    }
                    _ => return Err(self.error("Unhandled keyword.")),
                }
                if !self.matches(b',') {
                    break;
                }
            }
            self.expect(b'>')?;
        }
        m.graph = self.parse_graph()?;
        while !self.end_of_input() {
            m.functions.push(self.parse_function()?);
        }
        Ok(m)
    }
}

fn is_singleton(t: AttrType) -> bool {
    matches!(
        t,
        AttrType::Float
            | AttrType::Int
            | AttrType::String
            | AttrType::Tensor
            | AttrType::Graph
            | AttrType::SparseTensor
            | AttrType::TypeProto
    )
}

fn to_singleton(t: AttrType) -> AttrType {
    match t {
        AttrType::Floats => AttrType::Float,
        AttrType::Ints => AttrType::Int,
        AttrType::Strings => AttrType::String,
        AttrType::Tensors => AttrType::Tensor,
        AttrType::Graphs => AttrType::Graph,
        AttrType::SparseTensors => AttrType::SparseTensor,
        AttrType::TypeProtos => AttrType::TypeProto,
        other => other,
    }
}
