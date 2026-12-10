//! Name resolution: scopes, paths, types and members.
//!
//! A request parses the files that it needs again. The parses stay in a cache until the
//! request ends.

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::rc::Rc;

use tree_sitter::Node;

use crate::index::{self, Decl, FileId, ImplRef, Kind, ModId};
use crate::parse::{self, Parsed};
use crate::world::{Src, World};

/// The most parses that the cache of a request keeps.
const CACHE_SIZE: usize = 128;

/// The item declarations that a block or a declaration list can hold.
const ITEMS: &[&str] = &[
    "associated_type",
    "const_item",
    "enum_item",
    "function_item",
    "function_signature_item",
    "macro_definition",
    "mod_item",
    "static_item",
    "struct_item",
    "trait_item",
    "type_item",
    "union_item",
];

/// The deepest recursion of a resolution: it stops the cycles of aliases and traits.
const MAX_DEPTH: u32 = 32;

/// The most resolution steps of a request: a pathological crate never blocks the server.
const MAX_STEPS: u32 = 200_000;

/// The pattern nodes that a binding can be in.
const PATTERNS: &[&str] = &[
    "captured_pattern",
    "field_pattern",
    "mut_pattern",
    "or_pattern",
    "reference_pattern",
    "slice_pattern",
    "struct_pattern",
    "tuple_pattern",
    "tuple_struct_pattern",
];

/// The module lookups of a request, by module and name.
type Lookups = HashMap<(Src, ModId, String), Option<Vec<Res>>>;

/// A file of an index, parsed for one request.
#[derive(Clone)]
pub struct Ctx {
    pub file: FileId,
    pub parsed: Rc<Parsed>,
    pub src: Src,
}

/// The identity of a target: its file and the range of its name.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Def {
    pub end: u32,
    pub file: FileId,
    pub src: Src,
    pub start: u32,
}

/// What a name resolves to.
#[derive(Clone, Copy, Debug)]
pub enum Res {
    Item(Src, Decl),
    /// A binding, a generic parameter, an item in a block or a tuple field.
    Local(Def),
    Module(Src, ModId),
}

impl Res {
    #[must_use]
    pub fn src(&self) -> Src {
        match self {
            Res::Item(src, _) | Res::Module(src, _) => *src,
            Res::Local(def) => def.src,
        }
    }
}

pub struct Resolver<'w> {
    cache: RefCell<HashMap<(Src, FileId), Rc<Parsed>>>,
    depth: Cell<u32>,
    /// The results of the module lookups of the request. `None` while one is in progress.
    lookups: RefCell<Lookups>,
    pub root: u32,
    /// The steps of the request: each guard counts one.
    steps: Cell<u32>,
    pub world: &'w World,
}

impl<'w> Resolver<'w> {
    /// The parse of a file of an index.
    pub fn ctx(&self, src: Src, file: FileId) -> Option<Ctx> {
        if let Some(parsed) = self.cache.borrow().get(&(src, file)) {
            return Some(Ctx {
                file,
                parsed: Rc::clone(parsed),
                src,
            });
        }
        let index = self.world.index(src)?;
        let text = self.world.text(index.file_path(file)?)?;
        let parsed = Rc::new(Parsed::new(text)?);
        let mut cache = self.cache.borrow_mut();
        if cache.len() >= CACHE_SIZE {
            cache.clear();
        }
        cache.insert((src, file), Rc::clone(&parsed));
        Some(Ctx { file, parsed, src })
    }

    /// The parse of a file of an index: the root of the request, or a dependency.
    pub fn ctx_of_path(&self, src: Src, path: &Path) -> Option<Ctx> {
        let file = self.world.index(src)?.file(path)?;
        self.ctx(src, file)
    }

    /// The name range of a target. A module without a `mod` item gives the start of its file.
    pub fn def(&self, res: &Res) -> Option<Def> {
        match res {
            Res::Item(src, decl) => Some(Def {
                end: decl.end,
                file: decl.file,
                src: *src,
                start: decl.start,
            }),
            Res::Local(def) => Some(*def),
            Res::Module(src, module) => self.module_decl(*src, *module).or_else(|| {
                let file = self.module_file(*src, *module)?;
                Some(Def {
                    end: 0,
                    file,
                    src: *src,
                    start: 0,
                })
            }),
        }
    }

    /// The child module that a `mod name;` item declares.
    pub fn mod_item_target(&self, ctx: &Ctx, name: Node<'_>) -> Option<Res> {
        let module = self.module_at(ctx, name)?;
        let index = self.world.index(ctx.src)?;
        let child = child_module(&index, module, ctx.parsed.text_of(name))?;
        Some(Res::Module(ctx.src, child))
    }

    /// The file of a module that is a file, not an inline `mod m { … }`.
    pub fn module_file(&self, src: Src, module: ModId) -> Option<FileId> {
        let index = self.world.index(src)?;
        let position = index
            .files
            .iter()
            .position(|info| info.module == module && !info.expansion && !info.removed)?;
        u32::try_from(position).ok().map(FileId)
    }

    pub fn new(world: &'w World, root: u32) -> Resolver<'w> {
        Resolver {
            cache: RefCell::new(HashMap::new()),
            depth: Cell::new(0),
            lookups: RefCell::new(HashMap::new()),
            steps: Cell::new(0),
            root,
            world,
        }
    }

    /// The trait items of the same name in the traits and in the impls of a method.
    pub fn related(&self, res: &Res) -> Vec<Res> {
        self.related_items(res).unwrap_or_default()
    }

    /// What an identifier node resolves to. A declaration resolves to itself.
    pub fn resolve_node(&self, ctx: &Ctx, node: Node<'_>) -> Vec<Res> {
        self.resolve_node_inner(ctx, node).unwrap_or_default()
    }

    /// The type of a resolved name.
    pub fn ty_of_res(&self, res: &Res) -> Ty {
        let _guard = match self.guard() {
            None => return Ty::Unknown,
            Some(guard) => guard,
        };
        match res {
            Res::Item(src, decl) => self.ty_of_item(*src, *decl).unwrap_or(Ty::Unknown),
            Res::Local(def) => self.ty_of_local(*def).unwrap_or(Ty::Unknown),
            Res::Module(..) => Ty::Unknown,
        }
    }

    /// The bindings and the items of a block, before the node.
    fn block_scope(
        &self,
        ctx: &Ctx,
        block: Node<'_>,
        node: Node<'_>,
        name: &str,
        ns: Ns,
    ) -> Vec<Res> {
        let mut binding = None;
        let mut item = Vec::new();
        for statement in parse::children(block) {
            let kind = statement.kind();
            if kind == "let_declaration"
                && ns == Ns::Any
                && statement.end_byte() <= node.start_byte()
                && let Some(found) = statement
                    .child_by_field_name("pattern")
                    .and_then(|pattern| pattern_binding(ctx, pattern, name))
            {
                binding = Some(found);
            }
            if ITEMS.contains(&kind)
                && item_name(ctx, statement) == Some(name)
                && let Some(name_node) = statement.child_by_field_name("name")
            {
                item = vec![self.decl_res(ctx, name_node)];
            }
            if kind == "use_declaration" && item.is_empty() {
                item = self.use_in_block(ctx, statement, name);
            }
        }
        match binding {
            None => item,
            Some(found) => vec![local(ctx, found)],
        }
    }

    /// The declarations of a name in the Cargo package of a node. Lite does the same when the
    /// type of a receiver is unknown, and in the arguments of a macro.
    fn by_name(&self, ctx: &Ctx, node: Node<'_>, name: &str, kinds: &[Kind]) -> Vec<Res> {
        let index = match self.world.index(ctx.src) {
            None => return Vec::new(),
            Some(index) => index,
        };
        let package_of = |module: ModId| {
            index
                .module(module)
                .and_then(|info| index.crates.get(info.crate_id as usize))
                .map(|info| info.package.clone())
        };
        let package = match self.module_at(ctx, node).and_then(package_of) {
            None => return Vec::new(),
            Some(package) => package,
        };
        index
            .decls_named(name)
            .iter()
            .filter(|decl| {
                kinds.contains(&decl.kind) && package_of(decl.module).as_ref() == Some(&package)
            })
            .map(|decl| Res::Item(ctx.src, *decl))
            .collect()
    }

    /// The type of the expression in front of a call.
    fn call_type(&self, ctx: &Ctx, call: Node<'_>) -> Option<Ty> {
        let mut function = call.child_by_field_name("function")?;
        if function.kind() == "generic_function" {
            function = function.child_by_field_name("function")?;
        }
        match function.kind() {
            "field_expression" => {
                let receiver = self.infer(ctx, function.child_by_field_name("value")?);
                let field = ctx.parsed.text_of(function.child_by_field_name("field")?);
                let target = self.members(&receiver, field, true).into_iter().next()?;
                self.fn_return(&target, &receiver)
            }
            "identifier" => {
                let name = ctx.parsed.text_of(function);
                let target = self
                    .lookup(ctx, function, name, Ns::Any)
                    .into_iter()
                    .next()?;
                self.callee_type(&target, &Ty::Unknown)
            }
            "scoped_identifier" => {
                let qualifier = function
                    .child_by_field_name("path")
                    .and_then(|path| self.resolve_path(ctx, path).into_iter().next())
                    .map_or(Ty::Unknown, |res| self.ty_of_res(&res));
                let target = self.resolve_path(ctx, function).into_iter().next()?;
                self.callee_type(&target, &qualifier)
            }
            _ => None,
        }
    }

    /// The type of a call to a function, or of a tuple struct or variant constructor.
    fn callee_type(&self, target: &Res, self_ty: &Ty) -> Option<Ty> {
        match target {
            Res::Item(_, decl) if matches!(decl.kind, Kind::Fn | Kind::Method) => {
                self.fn_return(target, self_ty)
            }
            Res::Item(_, decl) if matches!(decl.kind, Kind::Struct | Kind::Variant) => {
                Some(self.ty_of_res(target))
            }
            _ => None,
        }
    }

    /// The crate root of a crate name: a crate of the same index, or a dependency.
    fn crate_res(&self, src: Src, name: &str) -> Option<Res> {
        let index = self.world.index(src)?;
        if let Some(module) = index.crate_named(name) {
            return Some(Res::Module(src, module));
        }
        let root = self.world.index(Src::Root(self.root))?;
        if let Some(module) = root.crate_named(name) {
            return Some(Res::Module(Src::Root(self.root), module));
        }
        let (dep, module) = self.world.dep_crate(self.root, name)?;
        Some(Res::Module(dep, module))
    }

    /// The declaration at a name node of an index, or a local item when the index lacks it.
    fn decl_res(&self, ctx: &Ctx, node: Node<'_>) -> Res {
        let start = offset(node.start_byte());
        let found = self.world.index(ctx.src).and_then(|index| {
            index
                .decls_named(ctx.parsed.text_of(node))
                .iter()
                .find(|decl| decl.file == ctx.file && decl.start == start)
                .copied()
        });
        match found {
            None => local(ctx, node),
            Some(decl) => Res::Item(ctx.src, decl),
        }
    }

    /// A declaration name resolves to its declaration, a binding to itself.
    fn declared_at(&self, ctx: &Ctx, node: Node<'_>, parent: Node<'_>) -> Option<Vec<Res>> {
        let named = parent.child_by_field_name("name") == Some(node);
        let kind = parent.kind();
        if named && (ITEMS.contains(&kind) || matches!(kind, "enum_variant" | "field_declaration"))
        {
            return Some(vec![self.decl_res(ctx, node)]);
        }
        if named && matches!(kind, "const_parameter" | "type_parameter") {
            return Some(vec![local(ctx, node)]);
        }
        if node.kind() == "shorthand_field_identifier" {
            let mut found = vec![local(ctx, node)];
            found.extend(self.struct_field(ctx, parent, ctx.parsed.text_of(node)));
            return Some(found);
        }
        if node.kind() == "field_identifier" && kind == "field_pattern" {
            return Some(self.struct_field(ctx, parent, ctx.parsed.text_of(node)));
        }
        if node.kind() == "identifier" && is_binding(ctx, node) {
            return Some(vec![local(ctx, node)]);
        }
        None
    }

    /// The traits of `#[derive(…)]` on a type.
    fn derives(&self, item: (Src, Decl)) -> Vec<(Src, Decl)> {
        let ctx = match self.ctx(item.0, item.1.file) {
            None => return Vec::new(),
            Some(ctx) => ctx,
        };
        let mut found = Vec::new();
        let mut current = name_node(&ctx, item.1.start, item.1.end)
            .and_then(|node| node.parent())
            .and_then(|node| node.prev_named_sibling());
        while let Some(attribute) = current {
            if !matches!(
                attribute.kind(),
                "attribute_item" | "block_comment" | "line_comment"
            ) {
                break;
            }
            current = attribute.prev_named_sibling();
            let inner = parse::children(attribute)
                .into_iter()
                .find(|n| n.kind() == "attribute");
            let inner = match inner {
                None => continue,
                Some(inner) => inner,
            };
            let is_derive = parse::children(inner)
                .first()
                .is_some_and(|first| ctx.parsed.text_of(*first) == "derive");
            if !is_derive {
                continue;
            }
            let arguments = match inner.child_by_field_name("arguments") {
                None => continue,
                Some(arguments) => arguments,
            };
            for ident in parse::children(arguments) {
                if ident.kind() != "identifier" {
                    continue;
                }
                for res in self.lookup(&ctx, ident, ctx.parsed.text_of(ident), Ns::Type) {
                    if let Res::Item(src, decl) = res
                        && decl.kind == Kind::Trait
                    {
                        found.push((src, decl));
                    }
                }
            }
        }
        found
    }
}

impl Resolver<'_> {
    /// The type of a field, with the generic arguments of its owner.
    fn field_type(&self, field: &Res, owner: &Ty) -> Option<Ty> {
        let def = self.def(field)?;
        let ctx = self.ctx(def.src, def.file)?;
        let node = ctx
            .parsed
            .tree
            .root_node()
            .descendant_for_byte_range(def.start as usize, def.end as usize)?;
        let (type_node, item) = match node.parent()? {
            declaration if declaration.kind() == "field_declaration" => (
                declaration.child_by_field_name("type")?,
                declaration.parent()?.parent()?,
            ),
            list => (outermost_at(node, def), list.parent()?),
        };
        let subst = Subst {
            params: generic_args(&ctx, item, owner),
            self_ty: None,
        };
        self.ty_from_type(&ctx, type_node, &subst)
    }

    /// The fields of a struct, a union or a variant. A number names a tuple field.
    fn fields_of(&self, item: (Src, Decl), name: &str) -> Vec<Res> {
        let (src, decl) = item;
        if !matches!(decl.kind, Kind::Struct | Kind::Union | Kind::Variant) {
            return Vec::new();
        }
        if let Ok(position) = name.parse::<usize>() {
            return self.tuple_field(item, position).into_iter().collect();
        }
        let index = match self.world.index(src) {
            None => return Vec::new(),
            Some(index) => index,
        };
        index
            .decls_named(name)
            .iter()
            .filter(|field| {
                field.kind == Kind::Field
                    && field.owner == Some(decl.name)
                    && field.file == decl.file
            })
            .map(|field| Res::Item(src, *field))
            .collect()
    }

    /// The first segment of a path, or a lone name.
    fn first_segment(&self, ctx: &Ctx, node: Node<'_>, ns: Ns) -> Vec<Res> {
        let text = ctx.parsed.text_of(node);
        let prefix = use_prefix(ctx, node);
        if let Some(prefix) = prefix {
            let module = match self.module_at(ctx, node) {
                None => return Vec::new(),
                Some(module) => module,
            };
            let mut segments = prefix;
            segments.push(text.to_string());
            return self.resolve_segments(ctx.src, module, &segments);
        }
        match text {
            "Self" => self.self_item(ctx, node).into_iter().collect(),
            "crate" | "self" | "super" => {
                let module = self.module_at(ctx, node);
                let index = self.world.index(ctx.src);
                let (module, index) = match (module, index) {
                    (Some(module), Some(index)) => (module, index),
                    _ => return Vec::new(),
                };
                special_module(&index, module, text)
                    .map(|module| Res::Module(ctx.src, module))
                    .into_iter()
                    .collect()
            }
            _ => self.lookup(ctx, node, text, ns),
        }
    }

    /// The type that a function returns, with `Self` and the generic arguments of the impl.
    fn fn_return(&self, function: &Res, self_ty: &Ty) -> Option<Ty> {
        let (src, decl) = match function {
            Res::Item(src, decl) => (src, decl),
            Res::Local(_) | Res::Module(..) => return None,
        };
        let ctx = self.ctx(*src, decl.file)?;
        let item = name_node(&ctx, decl.start, decl.end)?.parent()?;
        let return_type = item.child_by_field_name("return_type")?;
        let mut params = Vec::new();
        let owner = item.parent().and_then(|node| node.parent());
        if let Some(owner) = owner.filter(|owner| owner.kind() == "impl_item") {
            params = impl_args(&ctx, owner, self_ty);
        }
        let subst = Subst {
            params,
            self_ty: Some(self_ty.clone()),
        };
        self.ty_from_type(&ctx, return_type, &subst)
    }

    /// The traits that bound a generic parameter: its own bounds and the `where` clause.
    fn generic_bounds(&self, ctx: &Ctx, param: Node<'_>) -> Ty {
        let mut traits = Vec::new();
        let name = param
            .child_by_field_name("name")
            .map(|n| ctx.parsed.text_of(n));
        let mut bounds = param
            .child_by_field_name("bounds")
            .into_iter()
            .collect::<Vec<_>>();
        let item = param.parent().and_then(|node| node.parent());
        if let (Some(item), Some(name)) = (item, name) {
            for clause in parse::children(item)
                .into_iter()
                .filter(|n| n.kind() == "where_clause")
            {
                for predicate in parse::children(clause) {
                    let left = predicate
                        .child_by_field_name("left")
                        .map(|n| ctx.parsed.text_of(n));
                    if left == Some(name) {
                        bounds.extend(predicate.child_by_field_name("bounds"));
                    }
                }
            }
        }
        for bound in bounds {
            for type_node in parse::children(bound) {
                traits.extend(self.traits_of_type(ctx, type_node));
            }
        }
        Ty::Bounds(traits)
    }

    fn guard(&self) -> Option<Guard<'_>> {
        let depth = self.depth.get();
        let steps = self.steps.get();
        if depth >= MAX_DEPTH || steps >= MAX_STEPS {
            return None;
        }
        self.steps.set(steps + 1);
        self.depth.set(depth + 1);
        Some(Guard(&self.depth))
    }

    /// The items of the `impl` blocks of a type. The inherent blocks come first.
    fn impl_items(&self, item: (Src, Decl), name: &str) -> Vec<Res> {
        let mut inherent = Vec::new();
        let mut traits = Vec::new();
        for (ctx, start) in self.impls(item) {
            let node = match impl_at(&ctx, start) {
                None => continue,
                Some(node) => node,
            };
            let body = match node.child_by_field_name("body") {
                None => continue,
                Some(body) => body,
            };
            for child in parse::children(body) {
                if !ITEMS.contains(&child.kind()) || item_name(&ctx, child) != Some(name) {
                    continue;
                }
                let name_node = match child.child_by_field_name("name") {
                    None => continue,
                    Some(name_node) => name_node,
                };
                let res = self.decl_res(&ctx, name_node);
                match node.child_by_field_name("trait") {
                    None => inherent.push(res),
                    Some(_) => traits.push(res),
                }
            }
        }
        inherent.extend(traits);
        inherent
    }

    /// The `impl` blocks of a type, in its index and in the root of the request.
    fn impls(&self, item: (Src, Decl)) -> Vec<(Ctx, u32)> {
        let target = match self.def(&Res::Item(item.0, item.1)) {
            None => return Vec::new(),
            Some(target) => target,
        };
        let type_name = match self.world.index(item.0) {
            None => return Vec::new(),
            Some(own) => own.text(item.1.name).to_string(),
        };
        let mut sources = vec![item.0];
        if item.0 != Src::Root(self.root) {
            sources.push(Src::Root(self.root));
        }
        let mut found = Vec::new();
        for src in sources {
            let index = match self.world.index(src) {
                None => continue,
                Some(index) => index,
            };
            let refs: Vec<ImplRef> = index.impls_of(&type_name).to_vec();
            for impl_ref in refs {
                let ctx = match self.ctx(src, impl_ref.file) {
                    None => continue,
                    Some(ctx) => ctx,
                };
                let matches = impl_at(&ctx, impl_ref.start)
                    .and_then(|node| node.child_by_field_name("type"))
                    .is_some_and(|type_node| {
                        self.resolve_path(&ctx, type_node)
                            .iter()
                            .any(|res| self.def(res) == Some(target))
                    });
                if matches {
                    found.push((ctx, impl_ref.start));
                }
            }
        }
        found
    }

    /// The type of an expression, as far as the light inference goes.
    fn infer(&self, ctx: &Ctx, node: Node<'_>) -> Ty {
        self.infer_inner(ctx, node).unwrap_or(Ty::Unknown)
    }

    fn infer_inner(&self, ctx: &Ctx, node: Node<'_>) -> Option<Ty> {
        let _guard = self.guard()?;
        match node.kind() {
            "array_expression" => {
                let first = parse::children(node).into_iter().next()?;
                Some(Ty::Array(Box::new(self.infer(ctx, first))))
            }
            "call_expression" => self.call_type(ctx, node),
            "field_expression" => {
                let receiver = self.infer(ctx, node.child_by_field_name("value")?);
                let field = ctx.parsed.text_of(node.child_by_field_name("field")?);
                let target = self.members(&receiver, field, false).into_iter().next()?;
                self.field_type(&target, &receiver)
            }
            "identifier" => {
                let text = ctx.parsed.text_of(node);
                let target = self.lookup(ctx, node, text, Ns::Any).into_iter().next()?;
                Some(self.ty_of_res(&target))
            }
            "index_expression" => {
                match self.infer(ctx, parse::children(node).into_iter().next()?) {
                    Ty::Array(element) => Some(*element),
                    _ => None,
                }
            }
            "parenthesized_expression" | "reference_expression" | "unary_expression" => {
                let inner = parse::children(node).into_iter().last()?;
                Some(self.infer(ctx, inner))
            }
            "scoped_identifier" => {
                let target = self.resolve_path(ctx, node).into_iter().next()?;
                Some(self.ty_of_res(&target))
            }
            "self" => Some(self.self_type(ctx, node)),
            "struct_expression" => {
                let target = self
                    .resolve_path(ctx, node.child_by_field_name("name")?)
                    .into_iter()
                    .next()?;
                Some(self.ty_of_res(&target))
            }
            _ => None,
        }
    }

    /// The bindings, generic parameters and block items around a node.
    fn local_scope(&self, ctx: &Ctx, node: Node<'_>, name: &str, ns: Ns) -> Vec<Res> {
        let mut child = node;
        let mut current = node.parent();
        while let Some(scope) = current {
            let in_body = |field: &str| scope.child_by_field_name(field) == Some(child);
            let found: Vec<Res> = match scope.kind() {
                "block" => self.block_scope(ctx, scope, node, name, ns),
                "closure_expression" if ns == Ns::Any => {
                    parameters_binding(ctx, scope.child_by_field_name("parameters"), name)
                        .map_or_default(|found| vec![local(ctx, found)])
                }
                "for_expression" if ns == Ns::Any && in_body("body") => scope
                    .child_by_field_name("pattern")
                    .and_then(|pattern| pattern_binding(ctx, pattern, name))
                    .map_or_default(|found| vec![local(ctx, found)]),
                "function_item" | "function_signature_item" => {
                    let mut found = Vec::new();
                    if ns == Ns::Any && !in_body("parameters") {
                        found.extend(
                            parameters_binding(ctx, scope.child_by_field_name("parameters"), name)
                                .map(|n| local(ctx, n)),
                        );
                    }
                    if found.is_empty() {
                        found.extend(generic_param(ctx, scope, name).map(|n| local(ctx, n)));
                    }
                    found
                }
                "if_expression" | "while_expression"
                    if ns == Ns::Any && (in_body("consequence") || in_body("body")) =>
                {
                    scope
                        .child_by_field_name("condition")
                        .and_then(|condition| condition_binding(ctx, condition, name))
                        .map_or_default(|found| vec![local(ctx, found)])
                }
                "enum_item" | "impl_item" | "struct_item" | "trait_item" | "type_item"
                | "union_item" => {
                    generic_param(ctx, scope, name).map_or_default(|n| vec![local(ctx, n)])
                }
                "match_arm" if ns == Ns::Any && !in_body("pattern") => scope
                    .child_by_field_name("pattern")
                    .and_then(|pattern| pattern_binding(ctx, pattern, name))
                    .map_or_default(|found| vec![local(ctx, found)]),
                "mod_item" | "source_file" => return Vec::new(),
                _ => Vec::new(),
            };
            if !found.is_empty() {
                return found;
            }
            child = scope;
            current = scope.parent();
        }
        Vec::new()
    }

    /// A name in the scope of a node: the local scopes, then the module, then the crates.
    fn lookup(&self, ctx: &Ctx, node: Node<'_>, name: &str, ns: Ns) -> Vec<Res> {
        if name == "Self" {
            return self.self_item(ctx, node).into_iter().collect();
        }
        let found = self.local_scope(ctx, node, name, ns);
        if !found.is_empty() {
            return found;
        }
        let mut found = match self.module_at(ctx, node) {
            None => Vec::new(),
            Some(module) => self.lookup_in_module(ctx.src, module, name),
        };
        if found.is_empty() {
            found.extend(self.crate_res(ctx.src, name));
        }
        found
    }

    /// A name in a module: its items, then its `use` items, then its globs.
    /// Each pair of a module and a name is computed once in a request. A pair that is in
    /// progress gives nothing: it stops the cycles of globs.
    fn lookup_in_module(&self, src: Src, module: ModId, name: &str) -> Vec<Res> {
        let key = (src, module, name.to_string());
        if let Some(done) = self.lookups.borrow().get(&key) {
            return done.clone().unwrap_or_default();
        }
        self.lookups.borrow_mut().insert(key.clone(), None);
        let found = self.lookup_in_module_once(src, module, name);
        self.lookups.borrow_mut().insert(key, Some(found.clone()));
        found
    }

    fn lookup_in_module_once(&self, src: Src, module: ModId, name: &str) -> Vec<Res> {
        let _guard = match self.guard() {
            None => return Vec::new(),
            Some(guard) => guard,
        };
        let index = match self.world.index(src) {
            None => return Vec::new(),
            Some(index) => index,
        };
        let mut found: Vec<Res> = index
            .decls_named(name)
            .iter()
            .filter(|decl| decl.kind.is_item() && decl.module == module)
            .map(|decl| match decl.kind {
                Kind::Mod => child_module(&index, module, name)
                    .map_or(Res::Item(src, *decl), |child| Res::Module(src, child)),
                _ => Res::Item(src, *decl),
            })
            .collect();
        if found.is_empty() {
            found.extend(child_module(&index, module, name).map(|child| Res::Module(src, child)));
        }
        if found.is_empty() {
            found.extend(exported_macros(&index, src, module, name));
        }
        if !found.is_empty() {
            return found;
        }
        let info = match index.module(module) {
            None => return found,
            Some(info) => info,
        };
        for entry in info
            .uses
            .iter()
            .filter(|entry| entry.alias.is_some_and(|alias| index.text(alias) == name))
        {
            let path: Vec<String> = entry
                .path
                .iter()
                .map(|segment| index.text(*segment).to_string())
                .collect();
            found.extend(self.resolve_segments(src, module, &path));
        }
        if !found.is_empty() {
            return found;
        }
        for entry in info.uses.iter().filter(|entry| entry.alias.is_none()) {
            let path: Vec<String> = entry
                .path
                .iter()
                .map(|segment| index.text(*segment).to_string())
                .collect();
            for target in self.resolve_segments(src, module, &path) {
                match target {
                    Res::Module(target_src, target_module) => {
                        found.extend(self.lookup_in_module(target_src, target_module, name));
                    }
                    Res::Item(_, decl) if decl.kind == Kind::Enum => {
                        found.extend(self.variants(target, name));
                    }
                    Res::Item(..) | Res::Local(_) => {}
                }
            }
        }
        found
    }
}

impl Resolver<'_> {
    fn adt_members(&self, item: (Src, Decl), ty: &Ty, name: &str, call: bool) -> Vec<Res> {
        if !call {
            let fields = self.fields_of(item, name);
            if !fields.is_empty() {
                return fields;
            }
        }
        let found = self.impl_items(item, name);
        if !found.is_empty() {
            return found;
        }
        let mut seen = HashSet::new();
        let mut traits = Vec::new();
        let mut deref = Vec::new();
        for (ctx, start) in self.impls(item) {
            let node = match impl_at(&ctx, start) {
                None => continue,
                Some(node) => node,
            };
            let trait_node = match node.child_by_field_name("trait") {
                None => continue,
                Some(trait_node) => trait_node,
            };
            traits.extend(self.traits_of_type(&ctx, trait_node));
            if parse::type_name(trait_node, &ctx.parsed.text) == Some("Deref") {
                deref.extend(self.deref_target(&ctx, node, ty));
            }
        }
        traits.extend(self.derives(item));
        let found: Vec<Res> = traits
            .iter()
            .flat_map(|t| self.trait_items(*t, name, &mut seen))
            .collect();
        if !found.is_empty() {
            return found;
        }
        deref
            .iter()
            .flat_map(|target| self.members(target, name, call))
            .collect()
    }

    /// The `Target` of an `impl Deref`.
    fn deref_target(&self, ctx: &Ctx, node: Node<'_>, self_ty: &Ty) -> Option<Ty> {
        let body = node.child_by_field_name("body")?;
        let target = parse::children(body).into_iter().find(|child| {
            child.kind() == "type_item" && item_name(ctx, *child) == Some("Target")
        })?;
        let subst = Subst {
            params: Vec::new(),
            self_ty: Some(self_ty.clone()),
        };
        self.ty_from_type(ctx, target.child_by_field_name("type")?, &subst)
    }

    /// The `macro_rules!` of a name. The macros of the same crate come first.
    fn macros(&self, ctx: &Ctx, node: Node<'_>, name: &str) -> Vec<Res> {
        let index = match self.world.index(ctx.src) {
            None => return Vec::new(),
            Some(index) => index,
        };
        let crate_id = self
            .module_at(ctx, node)
            .and_then(|module| index.module(module))
            .map(|module| module.crate_id);
        let all: Vec<Decl> = index
            .decls_named(name)
            .iter()
            .filter(|decl| decl.kind == Kind::Macro)
            .copied()
            .collect();
        let same: Vec<Res> = all
            .iter()
            .filter(|decl| index.module(decl.module).map(|module| module.crate_id) == crate_id)
            .map(|decl| Res::Item(ctx.src, *decl))
            .collect();
        if !same.is_empty() {
            return same;
        }
        all.into_iter()
            .map(|decl| Res::Item(ctx.src, decl))
            .collect()
    }

    /// The fields and the methods of a type, through its impls, traits, derives and `Deref`.
    fn members(&self, ty: &Ty, name: &str, call: bool) -> Vec<Res> {
        let _guard = match self.guard() {
            None => return Vec::new(),
            Some(guard) => guard,
        };
        match ty {
            Ty::Adt { item, .. } => self.adt_members(*item, ty, name, call),
            Ty::Array(_) | Ty::Unknown => Vec::new(),
            Ty::Bounds(traits) => {
                let mut seen = HashSet::new();
                traits
                    .iter()
                    .flat_map(|item| self.trait_items(*item, name, &mut seen))
                    .collect()
            }
        }
    }

    /// The module of a node: the module of its file, then the inline modules around it.
    fn module_at(&self, ctx: &Ctx, node: Node<'_>) -> Option<ModId> {
        let index = self.world.index(ctx.src)?;
        let mut module = index.files.get(ctx.file.0 as usize)?.module;
        let mut names = Vec::new();
        let mut current = node.parent();
        while let Some(scope) = current {
            if scope.kind() == "mod_item" && scope.child_by_field_name("body").is_some() {
                names.extend(item_name(ctx, scope));
            }
            current = scope.parent();
        }
        for name in names.iter().rev() {
            module = child_module(&index, module, name)?;
        }
        Some(module)
    }

    /// The `mod` item that declares a module.
    fn module_decl(&self, src: Src, module: ModId) -> Option<Def> {
        let index = self.world.index(src)?;
        let info = index.module(module)?;
        let parent = info.parent?;
        let decl = index
            .decls_named(index.text(info.name))
            .iter()
            .find(|decl| decl.kind == Kind::Mod && decl.module == parent)
            .copied()?;
        self.def(&Res::Item(src, decl))
    }

    /// The trait of a trait item.
    fn owner_trait(&self, item: &Res) -> Option<Res> {
        let def = self.def(item)?;
        let ctx = self.ctx(def.src, def.file)?;
        let mut current = name_node(&ctx, def.start, def.end)?.parent();
        while let Some(node) = current {
            if node.kind() == "trait_item" {
                return Some(self.decl_res(&ctx, node.child_by_field_name("name")?));
            }
            current = node.parent();
        }
        None
    }

    /// A segment after a resolved prefix: a module item, a variant or an associated item.
    fn path_child(&self, parent: &Res, name: &str) -> Vec<Res> {
        let _guard = match self.guard() {
            None => return Vec::new(),
            Some(guard) => guard,
        };
        match parent {
            Res::Item(_, decl) => match decl.kind {
                Kind::Enum => {
                    let variants = self.variants(*parent, name);
                    if !variants.is_empty() {
                        return variants;
                    }
                    self.members(&self.ty_of_res(parent), name, true)
                }
                Kind::Struct | Kind::Trait | Kind::TypeAlias | Kind::Union => {
                    self.members(&self.ty_of_res(parent), name, true)
                }
                _ => Vec::new(),
            },
            Res::Local(_) => self.members(&self.ty_of_res(parent), name, true),
            Res::Module(src, module) => self.lookup_in_module(*src, *module, name),
        }
    }

    fn related_items(&self, res: &Res) -> Option<Vec<Res>> {
        let (src, decl) = match res {
            Res::Item(src, decl) => (src, decl),
            Res::Local(_) | Res::Module(..) => return None,
        };
        if !matches!(decl.kind, Kind::Const | Kind::Method | Kind::TypeAlias) {
            return None;
        }
        let ctx = self.ctx(*src, decl.file)?;
        let name_node = name_node(&ctx, decl.start, decl.end)?;
        let name = ctx.parsed.text_of(name_node);
        let owner = name_node.parent()?.parent()?.parent()?;
        let mut found = Vec::new();
        let trait_res = match owner.kind() {
            "impl_item" => {
                let trait_node = owner.child_by_field_name("trait")?;
                let traits = self.traits_of_type(&ctx, trait_node);
                for item in &traits {
                    found.extend(self.trait_items(*item, name, &mut HashSet::new()));
                }
                found.first().and_then(|first| self.owner_trait(first))
            }
            "trait_item" => Some(*res).and_then(|item| self.owner_trait(&item)),
            _ => None,
        };
        if let Some(trait_res) = trait_res {
            found.extend(self.trait_impl_items(&trait_res, name));
        }
        Some(found)
    }

    fn resolve_node_inner(&self, ctx: &Ctx, node: Node<'_>) -> Option<Vec<Res>> {
        let _guard = self.guard()?;
        let text = ctx.parsed.text_of(node);
        let parent = node.parent()?;
        if let Some(found) = self.declared_at(ctx, node, parent) {
            return Some(found);
        }
        let is_name = parent.child_by_field_name("name") == Some(node);
        let found = match parent.kind() {
            "field_expression" if parent.child_by_field_name("field") == Some(node) => {
                let call = parent.parent().is_some_and(|call| {
                    call.kind() == "call_expression"
                        && call.child_by_field_name("function") == Some(parent)
                });
                let receiver = self.infer(ctx, parent.child_by_field_name("value")?);
                let found = self.members(&receiver, text, call);
                if found.is_empty() && matches!(receiver, Ty::Unknown) {
                    return Some(self.by_name(ctx, node, text, &[Kind::Field, Kind::Method]));
                }
                found
            }
            "field_initializer" | "shorthand_field_initializer" => {
                let mut found = self.struct_field(ctx, parent, text);
                if parent.kind() == "shorthand_field_initializer" {
                    found.extend(self.lookup(ctx, node, text, Ns::Any));
                }
                found
            }
            "macro_invocation" => self.macros(ctx, node, text),
            "token_tree" => {
                let found = self.lookup(ctx, node, text, Ns::Any);
                if !found.is_empty() {
                    return Some(found);
                }
                self.by_name(ctx, node, text, &[Kind::Field, Kind::Method])
            }
            "scoped_identifier" | "scoped_type_identifier" if is_name => {
                self.resolve_path(ctx, parent)
            }
            "use_as_clause" if parent.child_by_field_name("alias") == Some(node) => {
                self.resolve_path(ctx, parent.child_by_field_name("path")?)
            }
            _ => {
                let ns = match parent.kind() {
                    "scoped_identifier" | "scoped_type_identifier" | "scoped_use_list" => Ns::Type,
                    _ => Ns::Any,
                };
                self.first_segment(ctx, node, ns)
            }
        };
        Some(found)
    }

    /// What a path node names: `a::b::C`, `C`, `crate::x`.
    fn resolve_path(&self, ctx: &Ctx, node: Node<'_>) -> Vec<Res> {
        let _guard = match self.guard() {
            None => return Vec::new(),
            Some(guard) => guard,
        };
        match node.kind() {
            "bracketed_type" => {
                let inner = match parse::children(node).into_iter().next() {
                    None => return Vec::new(),
                    Some(inner) => inner,
                };
                let target = match inner.kind() {
                    "qualified_type" => inner
                        .child_by_field_name("alias")
                        .or_else(|| inner.child_by_field_name("type")),
                    _ => Some(inner),
                };
                target.map_or_default(|target| self.resolve_path(ctx, target))
            }
            "crate" | "identifier" | "self" | "super" | "type_identifier" => {
                self.first_segment(ctx, node, Ns::Type)
            }
            "generic_type" => match node.child_by_field_name("type") {
                None => Vec::new(),
                Some(inner) => self.resolve_path(ctx, inner),
            },
            "scoped_identifier" | "scoped_type_identifier" => {
                let name = match node.child_by_field_name("name") {
                    None => return Vec::new(),
                    Some(name) => name,
                };
                let name = ctx.parsed.text_of(name);
                let parents = match node.child_by_field_name("path") {
                    None => self.crate_res(ctx.src, name).into_iter().collect(),
                    Some(path) => self.resolve_path(ctx, path),
                };
                parents
                    .iter()
                    .flat_map(|parent| self.path_child(parent, name))
                    .collect()
            }
            _ => Vec::new(),
        }
    }

    /// The segments of a `use` path, from a module.
    fn resolve_segments(&self, src: Src, module: ModId, segments: &[String]) -> Vec<Res> {
        let (first, rest) = match segments.split_first() {
            None => return Vec::new(),
            Some(parts) => parts,
        };
        let index = match self.world.index(src) {
            None => return Vec::new(),
            Some(index) => index,
        };
        let mut current: Vec<Res> = match special_module(&index, module, first) {
            None => self.lookup_in_module(src, module, first),
            Some(found) => vec![Res::Module(src, found)],
        };
        if current.is_empty() {
            current.extend(self.crate_res(src, first));
        }
        for segment in rest {
            let mut next = Vec::new();
            for parent in &current {
                next.extend(self.path_child(parent, segment));
            }
            current = next;
        }
        current
    }

    /// The type of an `impl` or a trait around a node, as a target.
    fn self_item(&self, ctx: &Ctx, node: Node<'_>) -> Option<Res> {
        let mut current = node.parent();
        while let Some(scope) = current {
            match scope.kind() {
                "impl_item" => {
                    return self
                        .resolve_path(ctx, scope.child_by_field_name("type")?)
                        .into_iter()
                        .next();
                }
                "trait_item" => {
                    return Some(self.decl_res(ctx, scope.child_by_field_name("name")?));
                }
                _ => current = scope.parent(),
            }
        }
        None
    }

    /// The type of `self` and `Self` at a node.
    fn self_type(&self, ctx: &Ctx, node: Node<'_>) -> Ty {
        let mut current = node.parent();
        while let Some(scope) = current {
            match scope.kind() {
                "impl_item" => {
                    return scope
                        .child_by_field_name("type")
                        .and_then(|type_node| self.ty_from_type(ctx, type_node, &Subst::default()))
                        .unwrap_or(Ty::Unknown);
                }
                "trait_item" => {
                    return match self.self_item(ctx, node) {
                        Some(Res::Item(src, decl)) => Ty::Bounds(vec![(src, decl)]),
                        _ => Ty::Unknown,
                    };
                }
                _ => current = scope.parent(),
            }
        }
        Ty::Unknown
    }

    /// The field of a struct literal or of a struct pattern.
    fn struct_field(&self, ctx: &Ctx, field: Node<'_>, name: &str) -> Vec<Res> {
        let owner = match field.parent() {
            None => return Vec::new(),
            Some(owner) => owner,
        };
        let type_node = match owner.kind() {
            "field_initializer_list" => owner
                .parent()
                .and_then(|literal| literal.child_by_field_name("name")),
            "struct_pattern" => owner.child_by_field_name("type"),
            _ => None,
        };
        let type_node = match type_node {
            None => return Vec::new(),
            Some(type_node) => type_node,
        };
        let mut found = Vec::new();
        for res in self.resolve_path(ctx, type_node) {
            let item = match res {
                Res::Item(src, decl) if decl.kind == Kind::Variant => Some((src, decl)),
                _ => match self.ty_of_res(&res) {
                    Ty::Adt { item, .. } => Some(item),
                    _ => None,
                },
            };
            found.extend(item.map_or_default(|item| self.fields_of(item, name)));
        }
        found
    }
}

impl Resolver<'_> {
    /// The items of the impls of a trait, for a rename of a trait method.
    fn trait_impl_items(&self, trait_res: &Res, name: &str) -> Vec<Res> {
        let target = match self.def(trait_res) {
            None => return Vec::new(),
            Some(target) => target,
        };
        let src = Src::Root(self.root);
        let index = match self.world.index(src) {
            None => return Vec::new(),
            Some(index) => index,
        };
        let mut found = Vec::new();
        for decl in index
            .decls_named(name)
            .iter()
            .filter(|decl| decl.trait_name.is_some())
        {
            let ctx = match self.ctx(src, decl.file) {
                None => continue,
                Some(ctx) => ctx,
            };
            let trait_node = name_node(&ctx, decl.start, decl.end)
                .and_then(|node| node.parent())
                .and_then(|node| node.parent())
                .and_then(|node| node.parent())
                .and_then(|owner| owner.child_by_field_name("trait"));
            let trait_node = match trait_node {
                None => continue,
                Some(trait_node) => trait_node,
            };
            let same = self
                .resolve_path(&ctx, trait_node)
                .iter()
                .any(|res| self.def(res) == Some(target));
            if same {
                found.push(Res::Item(src, *decl));
            }
        }
        found
    }

    /// The items of a trait, then of its supertraits.
    fn trait_items(&self, item: (Src, Decl), name: &str, seen: &mut HashSet<Def>) -> Vec<Res> {
        self.trait_items_inner(item, name, seen).unwrap_or_default()
    }

    fn trait_items_inner(
        &self,
        item: (Src, Decl),
        name: &str,
        seen: &mut HashSet<Def>,
    ) -> Option<Vec<Res>> {
        let _guard = self.guard()?;
        if !seen.insert(self.def(&Res::Item(item.0, item.1))?) {
            return None;
        }
        let ctx = self.ctx(item.0, item.1.file)?;
        let node = name_node(&ctx, item.1.start, item.1.end)?.parent()?;
        if let Some(body) = node.child_by_field_name("body") {
            let found: Vec<Res> = parse::children(body)
                .into_iter()
                .filter(|child| {
                    ITEMS.contains(&child.kind()) && item_name(&ctx, *child) == Some(name)
                })
                .filter_map(|child| child.child_by_field_name("name"))
                .map(|name_node| self.decl_res(&ctx, name_node))
                .collect();
            if !found.is_empty() {
                return Some(found);
            }
        }
        let mut found = Vec::new();
        for bound in node
            .child_by_field_name("bounds")
            .map_or_default(parse::children)
        {
            for parent in self.traits_of_type(&ctx, bound) {
                found.extend(self.trait_items(parent, name, seen));
            }
        }
        Some(found)
    }

    /// The traits that a bound or a trait reference names.
    fn traits_of_type(&self, ctx: &Ctx, node: Node<'_>) -> Vec<(Src, Decl)> {
        self.resolve_path(ctx, node)
            .into_iter()
            .filter_map(|res| match res {
                Res::Item(src, decl) if decl.kind == Kind::Trait => Some((src, decl)),
                _ => None,
            })
            .collect()
    }

    /// The type node of a field of a tuple struct or variant.
    fn tuple_field(&self, item: (Src, Decl), position: usize) -> Option<Res> {
        let ctx = self.ctx(item.0, item.1.file)?;
        let node = name_node(&ctx, item.1.start, item.1.end)?.parent()?;
        let body = node.child_by_field_name("body")?;
        if body.kind() != "ordered_field_declaration_list" {
            return None;
        }
        let mut cursor = body.walk();
        let field = body
            .children_by_field_name("type", &mut cursor)
            .nth(position)?;
        Some(local(&ctx, field))
    }

    /// The type that a type node names.
    fn ty_from_type(&self, ctx: &Ctx, node: Node<'_>, subst: &Subst) -> Option<Ty> {
        let _guard = self.guard()?;
        match node.kind() {
            "abstract_type" | "dynamic_type" => {
                let traits = self.traits_of_type(ctx, node.child_by_field_name("trait")?);
                Some(Ty::Bounds(traits))
            }
            "array_type" => Some(Ty::Array(Box::new(
                self.ty_from_type(ctx, node.child_by_field_name("element")?, subst)
                    .unwrap_or(Ty::Unknown),
            ))),
            "generic_type" => {
                let base = self.ty_from_type(ctx, node.child_by_field_name("type")?, subst)?;
                let item = match base {
                    Ty::Adt { item, .. } => item,
                    Ty::Array(_) | Ty::Bounds(_) | Ty::Unknown => return Some(base),
                };
                let args = node
                    .child_by_field_name("type_arguments")
                    .map_or_default(parse::children)
                    .into_iter()
                    .filter(|arg| arg.kind() != "lifetime")
                    .map(|arg| self.ty_from_type(ctx, arg, subst).unwrap_or(Ty::Unknown))
                    .collect();
                Some(Ty::Adt { args, item })
            }
            "identifier" | "type_identifier" => {
                let text = ctx.parsed.text_of(node);
                if let Some((_, ty)) = subst.params.iter().find(|(name, _)| name == text) {
                    return Some(ty.clone());
                }
                if text == "Self" {
                    return Some(
                        subst
                            .self_ty
                            .clone()
                            .unwrap_or_else(|| self.self_type(ctx, node)),
                    );
                }
                let target = self.resolve_path(ctx, node).into_iter().next()?;
                Some(self.ty_of_res(&target))
            }
            "pointer_type" | "reference_type" => {
                self.ty_from_type(ctx, node.child_by_field_name("type")?, subst)
            }
            "scoped_identifier" | "scoped_type_identifier" => {
                let target = self.resolve_path(ctx, node).into_iter().next()?;
                Some(self.ty_of_res(&target))
            }
            _ => None,
        }
    }

    fn ty_of_item(&self, src: Src, decl: Decl) -> Option<Ty> {
        match decl.kind {
            Kind::Const | Kind::Static | Kind::TypeAlias => {
                let ctx = self.ctx(src, decl.file)?;
                let item = name_node(&ctx, decl.start, decl.end)?.parent()?;
                self.ty_from_type(&ctx, item.child_by_field_name("type")?, &Subst::default())
            }
            Kind::Enum | Kind::Struct | Kind::Union => Some(Ty::Adt {
                args: Vec::new(),
                item: (src, decl),
            }),
            Kind::Field | Kind::Fn | Kind::Macro | Kind::Method | Kind::Mod => None,
            Kind::Trait => Some(Ty::Bounds(vec![(src, decl)])),
            Kind::Variant => {
                let index = self.world.index(src)?;
                let owner = index.text(decl.owner?);
                let item = index
                    .decls_named(owner)
                    .iter()
                    .find(|item| item.kind == Kind::Enum && item.file == decl.file)
                    .copied()?;
                Some(Ty::Adt {
                    args: Vec::new(),
                    item: (src, item),
                })
            }
        }
    }

    /// The type of a binding or of a generic parameter.
    fn ty_of_local(&self, def: Def) -> Option<Ty> {
        let ctx = self.ctx(def.src, def.file)?;
        let node = name_node(&ctx, def.start, def.end)?;
        let parent = node.parent()?;
        if parent.kind() == "type_parameter" {
            return Some(self.generic_bounds(&ctx, parent));
        }
        let mut child = node;
        let mut current = Some(parent);
        while let Some(scope) = current {
            match scope.kind() {
                "captured_pattern" | "mut_pattern" | "or_pattern" | "reference_pattern" => {}
                "field_pattern" => {
                    let name = scope
                        .child_by_field_name("name")
                        .map_or(ctx.parsed.text_of(child), |n| ctx.parsed.text_of(n));
                    let field = self.struct_field(&ctx, scope, name).into_iter().next()?;
                    return self.field_type(&field, &Ty::Unknown);
                }
                "for_expression" => {
                    return match self.infer(&ctx, scope.child_by_field_name("value")?) {
                        Ty::Array(element) => Some(*element),
                        _ => None,
                    };
                }
                "let_condition" => {
                    return Some(self.infer(&ctx, scope.child_by_field_name("value")?));
                }
                "let_declaration" => {
                    if let Some(type_node) = scope.child_by_field_name("type") {
                        return self.ty_from_type(&ctx, type_node, &Subst::default());
                    }
                    return Some(self.infer(&ctx, scope.child_by_field_name("value")?));
                }
                "parameter" => {
                    return self.ty_from_type(
                        &ctx,
                        scope.child_by_field_name("type")?,
                        &Subst::default(),
                    );
                }
                "tuple_struct_pattern" => {
                    let type_node = scope.child_by_field_name("type")?;
                    let position = parse::children(scope)
                        .into_iter()
                        .filter(|n| *n != type_node)
                        .position(|n| n == child)?;
                    let field = self
                        .resolve_path(&ctx, type_node)
                        .into_iter()
                        .find_map(|res| match res {
                            Res::Item(src, decl) => self.tuple_field((src, decl), position),
                            _ => None,
                        })?;
                    return self.field_type(&field, &Ty::Unknown);
                }
                _ => return None,
            }
            child = scope;
            current = scope.parent();
        }
        None
    }

    /// A `use` item in a block that brings the name.
    fn use_in_block(&self, ctx: &Ctx, statement: Node<'_>, name: &str) -> Vec<Res> {
        let argument = match statement.child_by_field_name("argument") {
            None => return Vec::new(),
            Some(argument) => argument,
        };
        let module = match self.module_at(ctx, statement) {
            None => return Vec::new(),
            Some(module) => module,
        };
        let mut parts = Vec::new();
        index::flatten_use(argument, &ctx.parsed.text, &[], &mut parts);
        parts
            .into_iter()
            .filter(|(alias, _)| alias.as_deref() == Some(name))
            .flat_map(|(_, path)| self.resolve_segments(ctx.src, module, &path))
            .collect()
    }

    /// The variants of an enum with a name.
    fn variants(&self, item: Res, name: &str) -> Vec<Res> {
        let (src, decl) = match item {
            Res::Item(src, decl) => (src, decl),
            Res::Local(_) | Res::Module(..) => return Vec::new(),
        };
        let index = match self.world.index(src) {
            None => return Vec::new(),
            Some(index) => index,
        };
        index
            .decls_named(name)
            .iter()
            .filter(|variant| {
                variant.kind == Kind::Variant
                    && variant.owner == Some(decl.name)
                    && variant.file == decl.file
            })
            .map(|variant| Res::Item(src, *variant))
            .collect()
    }
}

/// A type, as far as the resolver knows it.
#[derive(Clone, Debug)]
pub enum Ty {
    Adt {
        args: Vec<Ty>,
        item: (Src, Decl),
    },
    Array(Box<Ty>),
    /// A generic parameter, a trait object or `impl Trait`: only the traits are known.
    Bounds(Vec<(Src, Decl)>),
    Unknown,
}

/// Decrements the depth of the resolver when a step ends.
struct Guard<'a>(&'a Cell<u32>);

impl Drop for Guard<'_> {
    fn drop(&mut self) {
        self.0.set(self.0.get().saturating_sub(1));
    }
}

/// The namespace of a lookup. A path prefix never names a local binding.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Ns {
    Any,
    Type,
}

/// The values of the generic parameters, and of `Self`.
#[derive(Clone, Default)]
struct Subst {
    params: Vec<(String, Ty)>,
    self_ty: Option<Ty>,
}

/// The node of the identifier at a byte offset, or just before it.
#[must_use]
pub fn ident_at(parsed: &Parsed, offset: usize) -> Option<Node<'_>> {
    let root = parsed.tree.root_node();
    for at in [offset, offset.saturating_sub(1)] {
        let node = root.descendant_for_byte_range(at, at)?;
        let kind = node.kind();
        if parse::is_identifier(kind) || matches!(kind, "crate" | "self" | "super") {
            return Some(node);
        }
        if kind == "integer_literal"
            && node
                .parent()
                .is_some_and(|p| p.kind() == "field_expression")
        {
            return Some(node);
        }
    }
    None
}

/// The node of a name range.
#[must_use]
pub fn name_node(ctx: &Ctx, start: u32, end: u32) -> Option<Node<'_>> {
    ctx.parsed
        .tree
        .root_node()
        .descendant_for_byte_range(start as usize, end as usize)
}

fn child_module(index: &index::Index, module: ModId, name: &str) -> Option<ModId> {
    index
        .module(module)?
        .children
        .iter()
        .copied()
        .find(|child| {
            index
                .module(*child)
                .is_some_and(|info| index.text(info.name) == name)
        })
}

/// A binding of the `let` conditions of an `if` or a `while`.
fn condition_binding<'t>(ctx: &Ctx, condition: Node<'t>, name: &str) -> Option<Node<'t>> {
    match condition.kind() {
        "let_chain" => parse::children(condition)
            .into_iter()
            .filter_map(|part| condition_binding(ctx, part, name))
            .next_back(),
        "let_condition" => pattern_binding(ctx, condition.child_by_field_name("pattern")?, name),
        _ => None,
    }
}

/// The macros of a crate, for a path from its root: `#[macro_export]` puts them there.
fn exported_macros(index: &index::Index, src: Src, module: ModId, name: &str) -> Vec<Res> {
    let info = match index.module(module) {
        Some(info) if info.parent.is_none() => info,
        Some(_) | None => return Vec::new(),
    };
    index
        .decls_named(name)
        .iter()
        .filter(|decl| decl.kind == Kind::Macro)
        .filter(|decl| {
            index
                .module(decl.module)
                .is_some_and(|m| m.crate_id == info.crate_id)
        })
        .map(|decl| Res::Item(src, *decl))
        .collect()
}

/// The generic parameters of an item, with the arguments of a type.
fn generic_args(ctx: &Ctx, item: Node<'_>, ty: &Ty) -> Vec<(String, Ty)> {
    let args = match ty {
        Ty::Adt { args, .. } => args,
        Ty::Array(_) | Ty::Bounds(_) | Ty::Unknown => return Vec::new(),
    };
    let params = match item.child_by_field_name("type_parameters") {
        None => return Vec::new(),
        Some(params) => params,
    };
    parse::children(params)
        .into_iter()
        .filter(|param| param.kind() == "type_parameter")
        .filter_map(|param| param.child_by_field_name("name"))
        .zip(args.iter())
        .map(|(name, arg)| (ctx.parsed.text_of(name).to_string(), arg.clone()))
        .collect()
}

/// A generic parameter of an item.
fn generic_param<'t>(ctx: &Ctx, item: Node<'t>, name: &str) -> Option<Node<'t>> {
    parse::children(item.child_by_field_name("type_parameters")?)
        .into_iter()
        .filter_map(|param| param.child_by_field_name("name"))
        .find(|param| ctx.parsed.text_of(*param) == name)
}

/// The arguments of the type of an impl: `impl<T> W<T>` maps `T` to the argument of `W`.
fn impl_args(ctx: &Ctx, owner: Node<'_>, self_ty: &Ty) -> Vec<(String, Ty)> {
    let args = match self_ty {
        Ty::Adt { args, .. } => args,
        Ty::Array(_) | Ty::Bounds(_) | Ty::Unknown => return Vec::new(),
    };
    let arguments = owner
        .child_by_field_name("type")
        .and_then(|type_node| type_node.child_by_field_name("type_arguments"));
    let arguments = match arguments {
        None => return Vec::new(),
        Some(arguments) => arguments,
    };
    parse::children(arguments)
        .into_iter()
        .filter(|arg| arg.kind() != "lifetime")
        .zip(args.iter())
        .filter(|(arg, _)| arg.kind() == "type_identifier")
        .map(|(arg, ty)| (ctx.parsed.text_of(arg).to_string(), ty.clone()))
        .collect()
}

/// The `impl` item that starts at a byte offset.
fn impl_at(ctx: &Ctx, start: u32) -> Option<Node<'_>> {
    let mut node = ctx
        .parsed
        .tree
        .root_node()
        .descendant_for_byte_range(start as usize, start as usize)?;
    loop {
        if node.kind() == "impl_item" && node.start_byte() == start as usize {
            return Some(node);
        }
        node = node.parent()?;
    }
}

/// True when an identifier is a new binding of a pattern, not a reference.
fn is_binding(ctx: &Ctx, node: Node<'_>) -> bool {
    if ctx.parsed.text_of(node).starts_with(char::is_uppercase) {
        return false;
    }
    let mut child = node;
    let mut current = node.parent();
    while let Some(parent) = current {
        let kind = parent.kind();
        if kind == "tuple_struct_pattern" && parent.child_by_field_name("type") == Some(child) {
            return false;
        }
        if !PATTERNS.contains(&kind) {
            return match kind {
                "closure_parameters" | "match_pattern" => true,
                "for_expression" | "let_condition" | "let_declaration" | "parameter" => {
                    parent.child_by_field_name("pattern") == Some(child)
                }
                _ => false,
            };
        }
        child = parent;
        current = parent.parent();
    }
    false
}

fn item_name<'c>(ctx: &'c Ctx, item: Node<'_>) -> Option<&'c str> {
    item.child_by_field_name("name")
        .map(|name| ctx.parsed.text_of(name))
}

/// A local target: the range of a node in the file of the context.
fn local(ctx: &Ctx, node: Node<'_>) -> Res {
    Res::Local(Def {
        end: offset(node.end_byte()),
        file: ctx.file,
        src: ctx.src,
        start: offset(node.start_byte()),
    })
}

fn offset(value: usize) -> u32 {
    u32::try_from(value).unwrap_or(u32::MAX)
}

/// The largest node with the same range: a tuple field type `W<T>` and not `W`.
fn outermost_at(node: Node<'_>, def: Def) -> Node<'_> {
    let mut current = node;
    while let Some(parent) = current.parent() {
        if parent.start_byte() != def.start as usize || parent.end_byte() != def.end as usize {
            break;
        }
        current = parent;
    }
    current
}

/// A binding of the parameters of a function or a closure.
fn parameters_binding<'t>(ctx: &Ctx, parameters: Option<Node<'t>>, name: &str) -> Option<Node<'t>> {
    parse::children(parameters?)
        .into_iter()
        .find_map(|param| match param.kind() {
            "parameter" => pattern_binding(ctx, param.child_by_field_name("pattern")?, name),
            _ => pattern_binding(ctx, param, name),
        })
}

/// The identifier of a pattern that binds a name.
fn pattern_binding<'t>(ctx: &Ctx, pattern: Node<'t>, name: &str) -> Option<Node<'t>> {
    let kind = pattern.kind();
    if matches!(kind, "identifier" | "shorthand_field_identifier") {
        let text = ctx.parsed.text_of(pattern);
        return (text == name && !text.starts_with(char::is_uppercase)).then_some(pattern);
    }
    if kind == "match_pattern" {
        let condition = pattern.child_by_field_name("condition");
        return parse::children(pattern)
            .into_iter()
            .filter(|child| Some(*child) != condition)
            .find_map(|child| pattern_binding(ctx, child, name));
    }
    if !PATTERNS.contains(&kind) {
        return None;
    }
    let type_node = pattern.child_by_field_name("type");
    parse::children(pattern)
        .into_iter()
        .filter(|child| Some(*child) != type_node)
        .find_map(|child| match child.kind() {
            "field_identifier" => None,
            _ => pattern_binding(ctx, child, name),
        })
}

/// The module that `crate`, `self` or `super` names.
fn special_module(index: &index::Index, module: ModId, keyword: &str) -> Option<ModId> {
    match keyword {
        "crate" => {
            let mut current = module;
            while let Some(parent) = index.module(current)?.parent {
                current = parent;
            }
            Some(current)
        }
        "self" => Some(module),
        "super" => index.module(module)?.parent,
        _ => None,
    }
}

/// The path before a name in a `use` tree: `use a::{b, c::d}` gives `a` for `b` and for `c`.
/// `None` outside a `use` tree, and for the later segments of a scoped path.
fn use_prefix(ctx: &Ctx, node: Node<'_>) -> Option<Vec<String>> {
    let parent = node.parent()?;
    if matches!(
        parent.kind(),
        "scoped_identifier" | "scoped_use_list" | "use_wildcard"
    ) && parent.child_by_field_name("name") == Some(node)
    {
        return None;
    }
    let mut lists = Vec::new();
    let mut child = node;
    let mut current = Some(parent);
    while let Some(scope) = current {
        match scope.kind() {
            "scoped_identifier" if scope.child_by_field_name("path") == Some(child) => {}
            "scoped_use_list" if scope.child_by_field_name("list") == Some(child) => {
                lists.extend(scope.child_by_field_name("path"));
            }
            "scoped_use_list" | "use_as_clause" | "use_list" | "use_wildcard" => {}
            "use_declaration" => {
                let mut prefix = Vec::new();
                for path in lists.iter().rev() {
                    prefix.extend(index::segments(*path, &ctx.parsed.text));
                }
                return Some(prefix);
            }
            _ => return None,
        }
        child = scope;
        current = scope.parent();
    }
    None
}
