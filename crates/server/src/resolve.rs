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
use crate::offset::{to_u32, to_usize};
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

/// A struct, an enum or a union, with its generic arguments.
#[derive(Clone, Debug)]
pub struct Adt {
    pub args: Vec<Ty>,
    pub item: (Src, Decl),
}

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
    pub const fn src(&self) -> Src {
        match self {
            Self::Item(src, _) | Self::Module(src, _) => return *src,
            Self::Local(def) => return def.src,
        }
    }
}

pub struct Resolver<'world> {
    cache: RefCell<HashMap<(Src, FileId), Rc<Parsed>>>,
    /// The results of `is_confined` for the items of the `impl` and `trait` blocks.
    confined: RefCell<HashMap<Def, bool>>,
    depth: Cell<u32>,
    /// The results of the module lookups of the request. `None` while one is in progress.
    lookups: RefCell<Lookups>,
    root: u32,
    /// The steps of the request: each guard counts one.
    steps: Cell<u32>,
    world: &'world World,
}

impl<'world> Resolver<'world> {
    /// The parse of a file of an index.
    pub fn ctx(&self, src: Src, file: FileId) -> Option<Ctx> {
        match self.cache.borrow().get(&(src, file)) {
            None => {}
            Some(parsed) => {
                return Some(Ctx {
                    file,
                    parsed: Rc::clone(parsed),
                    src,
                });
            }
        }
        let index = match self.world.index(src) {
            None => return None,
            Some(index) => index,
        };
        let parsed = match index
            .file_path(file)
            .and_then(|path| return self.world.text(path))
            .and_then(Parsed::new)
        {
            None => return None,
            Some(parsed) => Rc::new(parsed),
        };
        let mut cache = self.cache.borrow_mut();
        if cache.len() >= CACHE_SIZE {
            cache.clear();
        }
        cache.insert((src, file), Rc::clone(&parsed));
        return Some(Ctx { file, parsed, src });
    }

    /// The parse of a file of an index: the root of the request, or a dependency.
    pub fn ctx_of_path(&self, src: Src, path: &Path) -> Option<Ctx> {
        let file = match self
            .world
            .index(src)
            .and_then(|index| return index.file(path))
        {
            None => return None,
            Some(file) => file,
        };
        return self.ctx(src, file);
    }

    /// The name range of a target. A module without a `mod` item gives the start of its file.
    pub fn def(&self, res: &Res) -> Option<Def> {
        match res {
            Res::Item(src, decl) => {
                return Some(Def {
                    end: decl.end,
                    file: decl.file,
                    src: *src,
                    start: decl.start,
                });
            }
            Res::Local(def) => return Some(*def),
            Res::Module(src, module) => {
                return self.module_decl(*src, *module).or_else(|| {
                    return self.module_file(*src, *module).map(|file| {
                        return Def {
                            end: 0,
                            file,
                            src: *src,
                            start: 0,
                        };
                    });
                });
            }
        }
    }

    /// True when the request used its budget: names that resolve can have no target.
    pub const fn exhausted(&self) -> bool {
        return self.steps.get() >= MAX_STEPS;
    }

    /// True when only the block of a declaration can name it. An `impl` in a block can be for a
    /// type of the module: its items are visible outside the block.
    pub fn is_confined(&self, src: Src, decl: &Decl) -> bool {
        if !decl.in_block {
            return false;
        }
        if decl.owner.is_none() || matches!(decl.kind, Kind::Field | Kind::Variant) {
            return true;
        }
        let key = Def {
            end: decl.end,
            file: decl.file,
            src,
            start: decl.start,
        };
        match self.confined.borrow().get(&key) {
            None => {}
            Some(known) => return *known,
        }
        let ctx = match self.ctx(src, decl.file) {
            None => return false,
            Some(ctx) => ctx,
        };
        let owner = name_node(&ctx, decl.start, decl.end)
            .and_then(|name| return self.self_item(&ctx, name));
        let confined = match owner {
            None | Some(Res::Local(_) | Res::Module(..)) => false,
            Some(Res::Item(_, owner)) => owner.in_block,
        };
        self.confined.borrow_mut().insert(key, confined);
        return confined;
    }

    /// The child module that a `mod name;` item declares.
    pub fn mod_item_target(&self, ctx: &Ctx, name: Node<'_>) -> Option<Res> {
        let module = match self.module_at(ctx, name) {
            None => return None,
            Some(module) => module,
        };
        let index = match self.world.index(ctx.src) {
            None => return None,
            Some(index) => index,
        };
        let child = match child_module(&index, module, ctx.parsed.text_of(name)) {
            None => return None,
            Some(child) => child,
        };
        return Some(Res::Module(ctx.src, child));
    }

    /// The file of a module that is a file, not an inline `mod m { … }`.
    pub fn module_file(&self, src: Src, module: ModId) -> Option<FileId> {
        let index = match self.world.index(src) {
            None => return None,
            Some(index) => index,
        };
        return index.module_file(module);
    }

    pub fn new(world: &'world World, root: u32) -> Self {
        return Resolver {
            cache: RefCell::new(HashMap::new()),
            confined: RefCell::new(HashMap::new()),
            depth: Cell::new(0),
            lookups: RefCell::new(HashMap::new()),
            steps: Cell::new(0),
            root,
            world,
        };
    }

    /// The trait items of the same name in the traits and in the impls of a method.
    pub fn related(&self, res: &Res) -> Vec<Res> {
        return self.related_items(res).unwrap_or_default();
    }

    /// What an identifier node resolves to. A declaration resolves to itself.
    pub fn resolve_node(&self, ctx: &Ctx, node: Node<'_>) -> Vec<Res> {
        return self.resolve_node_inner(ctx, node).unwrap_or_default();
    }

    pub const fn root(&self) -> u32 {
        return self.root;
    }

    /// The type of a resolved name.
    pub fn ty_of_res(&self, res: &Res) -> Ty {
        let _guard = match self.guard() {
            None => return Ty::Unknown,
            Some(guard) => guard,
        };
        match res {
            Res::Item(src, decl) => return self.ty_of_item(*src, *decl).unwrap_or(Ty::Unknown),
            Res::Local(def) => return self.ty_of_local(*def).unwrap_or(Ty::Unknown),
            Res::Module(..) => return Ty::Unknown,
        }
    }

    pub const fn world(&self) -> &'world World {
        return self.world;
    }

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
        let from_traits: Vec<Res> = traits
            .iter()
            .flat_map(|item_trait| return self.trait_items(*item_trait, name, &mut seen))
            .collect();
        if !from_traits.is_empty() {
            return from_traits;
        }
        return deref
            .iter()
            .flat_map(|target| return self.members(target, name, call))
            .collect();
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
            {
                match statement
                    .child_by_field_name("pattern")
                    .and_then(|pattern| return pattern_binding(ctx, pattern, name))
                {
                    None => {}
                    Some(found) => {
                        binding = Some(found);
                    }
                }
            }
            if ITEMS.contains(&kind) && item_name(ctx, statement) == Some(name) {
                match statement.child_by_field_name("name") {
                    None => {}
                    Some(name_node) => {
                        item = vec![self.decl_res(ctx, name_node)];
                    }
                }
            }
            if kind == "use_declaration" && item.is_empty() {
                item = self.use_in_block(ctx, statement, name);
            }
        }
        match binding {
            None => return item,
            Some(found) => return vec![local(ctx, found)],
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
            return index
                .crate_info(module)
                .map(|info| return info.package.clone());
        };
        let package = match self.module_at(ctx, node).and_then(package_of) {
            None => return Vec::new(),
            Some(package) => package,
        };
        return index
            .decls_named(name)
            .iter()
            .filter(|decl| {
                return kinds.contains(&decl.kind)
                    && package_of(decl.module).as_ref() == Some(&package)
                    && (!self.is_confined(ctx.src, decl) || in_same_function(ctx, node, decl));
            })
            .map(|decl| return Res::Item(ctx.src, *decl))
            .collect();
    }

    /// The type of the expression in front of a call.
    fn call_type(&self, ctx: &Ctx, call: Node<'_>) -> Option<Ty> {
        let mut function = match call.child_by_field_name("function") {
            None => return None,
            Some(function) => function,
        };
        if function.kind() == "generic_function" {
            function = match function.child_by_field_name("function") {
                None => return None,
                Some(inner) => inner,
            };
        }
        match function.kind() {
            "field_expression" => {
                let receiver = match self.value_type(ctx, function) {
                    None => return None,
                    Some(receiver) => receiver,
                };
                let field = match function.child_by_field_name("field") {
                    None => return None,
                    Some(field) => ctx.parsed.text_of(field),
                };
                let target = match self.members(&receiver, field, true).into_iter().next() {
                    None => return None,
                    Some(target) => target,
                };
                return self.fn_return(&target, &receiver);
            }
            "identifier" => {
                let name = ctx.parsed.text_of(function);
                let target = match self.lookup(ctx, function, name, Ns::Any).into_iter().next() {
                    None => return None,
                    Some(target) => target,
                };
                return self.callee_type(&target, &Ty::Unknown);
            }
            "scoped_identifier" => {
                let qualifier = function
                    .child_by_field_name("path")
                    .and_then(|path| return self.resolve_path(ctx, path).into_iter().next())
                    .map_or(Ty::Unknown, |res| return self.ty_of_res(&res));
                let target = match self.resolve_path(ctx, function).into_iter().next() {
                    None => return None,
                    Some(target) => target,
                };
                return self.callee_type(&target, &qualifier);
            }
            _ => return None,
        }
    }

    /// The type of a call to a function, or of a tuple struct or variant constructor.
    fn callee_type(&self, target: &Res, self_ty: &Ty) -> Option<Ty> {
        match target {
            Res::Item(_, decl) if matches!(decl.kind, Kind::Fn | Kind::Method) => {
                return self.fn_return(target, self_ty);
            }
            Res::Item(_, decl) if matches!(decl.kind, Kind::Struct | Kind::Variant) => {
                return Some(self.ty_of_res(target));
            }
            Res::Item(..) | Res::Local(_) | Res::Module(..) => return None,
        }
    }

    /// The crate root of a crate name: a crate of the same index, or a dependency.
    fn crate_res(&self, src: Src, name: &str) -> Option<Res> {
        let index = match self.world.index(src) {
            None => return None,
            Some(index) => index,
        };
        match index.crate_named(name) {
            None => {}
            Some(module) => return Some(Res::Module(src, module)),
        }
        let root = match self.world.index(Src::Root(self.root)) {
            None => return None,
            Some(root) => root,
        };
        match root.crate_named(name) {
            None => {}
            Some(module) => return Some(Res::Module(Src::Root(self.root), module)),
        }
        return self
            .world
            .dep_crate(self.root, name)
            .map(|(dep, module)| return Res::Module(dep, module));
    }

    /// The declaration at a name node of an index, or a local item when the index lacks it.
    fn decl_res(&self, ctx: &Ctx, node: Node<'_>) -> Res {
        let start = to_u32(node.start_byte());
        let found = self.world.index(ctx.src).and_then(|index| {
            return index
                .decls_named(ctx.parsed.text_of(node))
                .iter()
                .find(|decl| return decl.file == ctx.file && decl.start == start)
                .copied();
        });
        match found {
            None => return local(ctx, node),
            Some(decl) => return Res::Item(ctx.src, decl),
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
        return None;
    }

    /// The `Target` of an `impl Deref`.
    fn deref_target(&self, ctx: &Ctx, node: Node<'_>, self_ty: &Ty) -> Option<Ty> {
        let body = match node.child_by_field_name("body") {
            None => return None,
            Some(body) => body,
        };
        let target = match parse::children(body).into_iter().find(|child| {
            return child.kind() == "type_item" && item_name(ctx, *child) == Some("Target");
        }) {
            None => return None,
            Some(target) => target,
        };
        let subst = Subst {
            params: Vec::new(),
            self_ty: Some(self_ty.clone()),
        };
        let type_node = match target.child_by_field_name("type") {
            None => return None,
            Some(type_node) => type_node,
        };
        return self.ty_from_type(ctx, type_node, &subst);
    }

    /// The traits of `#[derive(…)]` on a type.
    fn derives(&self, item: (Src, Decl)) -> Vec<(Src, Decl)> {
        let ctx = match self.ctx(item.0, item.1.file) {
            None => return Vec::new(),
            Some(ctx) => ctx,
        };
        let mut found = Vec::new();
        let mut current =
            declaration_node(&ctx, &item.1).and_then(|node| return node.prev_named_sibling());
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
                .find(|child| return child.kind() == "attribute");
            let inner = match inner {
                None => continue,
                Some(inner) => inner,
            };
            let is_derive = parse::children(inner)
                .first()
                .is_some_and(|first| return ctx.parsed.text_of(*first) == "derive");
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
                    match res {
                        Res::Item(src, decl) if decl.kind == Kind::Trait => {
                            found.push((src, decl));
                        }
                        Res::Item(..) | Res::Local(_) | Res::Module(..) => {}
                    }
                }
            }
        }
        return found;
    }

    /// The type of a field, with the generic arguments of its owner.
    fn field_type(&self, field: &Res, owner: &Ty) -> Option<Ty> {
        let def = match self.def(field) {
            None => return None,
            Some(def) => def,
        };
        let ctx = match self.ctx(def.src, def.file) {
            None => return None,
            Some(ctx) => ctx,
        };
        let node = match name_node(&ctx, def.start, def.end) {
            None => return None,
            Some(node) => node,
        };
        let parent = match node.parent() {
            None => return None,
            Some(parent) => parent,
        };
        // The node of a tuple field is its type: its parent is the list of the fields.
        let (declared, list) = match parent.kind() {
            "field_declaration" => (parent.child_by_field_name("type"), parent.parent()),
            _ => (Some(outermost_at(node, def)), Some(parent)),
        };
        let item = list.and_then(|fields| return fields.parent());
        let (type_node, item) = match (declared, item) {
            (Some(type_node), Some(item)) => (type_node, item),
            _ => return None,
        };
        let subst = Subst {
            params: generic_args(&ctx, item, owner),
            self_ty: None,
        };
        return self.ty_from_type(&ctx, type_node, &subst);
    }

    /// The fields of a struct, a union or a variant. A number names a tuple field.
    fn fields_of(&self, item: (Src, Decl), name: &str) -> Vec<Res> {
        let (src, decl) = item;
        if !matches!(decl.kind, Kind::Struct | Kind::Union | Kind::Variant) {
            return Vec::new();
        }
        match name.parse::<usize>() {
            Err(_) => {}
            Ok(position) => return self.tuple_field(item, position).into_iter().collect(),
        }
        let index = match self.world.index(src) {
            None => return Vec::new(),
            Some(index) => index,
        };
        let ctx = match self.ctx(src, decl.file) {
            None => return Vec::new(),
            Some(ctx) => ctx,
        };
        return index
            .decls_named(name)
            .iter()
            .filter(|field| {
                return field.kind == Kind::Field
                    && field.owner == Some(decl.name)
                    && is_member(&ctx, &decl, field);
            })
            .map(|field| return Res::Item(src, *field))
            .collect();
    }

    /// The first segment of a path, or a lone name.
    fn first_segment(&self, ctx: &Ctx, node: Node<'_>, ns: Ns) -> Vec<Res> {
        let text = ctx.parsed.text_of(node);
        let prefix = use_prefix(ctx, node);
        match prefix {
            None => {}
            Some(prefix) => {
                let module = match self.module_at(ctx, node) {
                    None => return Vec::new(),
                    Some(module) => module,
                };
                let mut segments = prefix;
                segments.push(text.to_owned());
                return self.resolve_segments(ctx.src, module, &segments);
            }
        }
        match text {
            "Self" => return self.self_item(ctx, node).into_iter().collect(),
            "crate" | "self" | "super" => {
                let module = self.module_at(ctx, node);
                let index = self.world.index(ctx.src);
                let (module, index) = match (module, index) {
                    (Some(module), Some(index)) => (module, index),
                    _ => return Vec::new(),
                };
                return special_module(&index, module, text)
                    .map(|module| return Res::Module(ctx.src, module))
                    .into_iter()
                    .collect();
            }
            _ => return self.lookup(ctx, node, text, ns),
        }
    }

    /// The type that a function returns, with `Self` and the generic arguments of the impl.
    fn fn_return(&self, function: &Res, self_ty: &Ty) -> Option<Ty> {
        let (src, decl) = match function {
            Res::Item(src, decl) => (src, decl),
            Res::Local(_) | Res::Module(..) => return None,
        };
        let ctx = match self.ctx(*src, decl.file) {
            None => return None,
            Some(ctx) => ctx,
        };
        let item = match declaration_node(&ctx, decl) {
            None => return None,
            Some(item) => item,
        };
        let return_type = match item.child_by_field_name("return_type") {
            None => return None,
            Some(return_type) => return_type,
        };
        let mut params = Vec::new();
        let owner = item.parent().and_then(|node| return node.parent());
        match owner.filter(|owner| return owner.kind() == "impl_item") {
            None => {}
            Some(owner) => {
                params = impl_args(&ctx, owner, self_ty);
            }
        }
        let subst = Subst {
            params,
            self_ty: Some(self_ty.clone()),
        };
        return self.ty_from_type(&ctx, return_type, &subst);
    }

    /// The traits that bound a generic parameter: its own bounds and the `where` clause.
    fn generic_bounds(&self, ctx: &Ctx, param: Node<'_>) -> Ty {
        let mut traits = Vec::new();
        let name = param
            .child_by_field_name("name")
            .map(|node| return ctx.parsed.text_of(node));
        let mut bounds = param
            .child_by_field_name("bounds")
            .into_iter()
            .collect::<Vec<_>>();
        let item = param.parent().and_then(|node| return node.parent());
        match (item, name) {
            (None, _) | (_, None) => {}
            (Some(item), Some(name)) => {
                for clause in parse::children(item)
                    .into_iter()
                    .filter(|child| return child.kind() == "where_clause")
                {
                    for predicate in parse::children(clause) {
                        let left = predicate
                            .child_by_field_name("left")
                            .map(|node| return ctx.parsed.text_of(node));
                        if left == Some(name) {
                            bounds.extend(predicate.child_by_field_name("bounds"));
                        }
                    }
                }
            }
        }
        for bound in bounds {
            for type_node in parse::children(bound) {
                traits.extend(self.traits_of_type(ctx, type_node));
            }
        }
        return Ty::Bounds(traits);
    }

    fn guard(&self) -> Option<Guard<'_>> {
        let depth = self.depth.get();
        let steps = self.steps.get();
        if depth >= MAX_DEPTH || steps >= MAX_STEPS {
            return None;
        }
        self.steps.set(steps.saturating_add(1));
        self.depth.set(depth.saturating_add(1));
        return Some(Guard(&self.depth));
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
        return inherent;
    }

    /// The `impl` blocks of a type, in its index and in the root of the request.
    fn impls(&self, item: (Src, Decl)) -> Vec<(Ctx, u32)> {
        let target = match self.def(&Res::Item(item.0, item.1)) {
            None => return Vec::new(),
            Some(target) => target,
        };
        let type_name = match self.world.index(item.0) {
            None => return Vec::new(),
            Some(own) => own.text(item.1.name).to_owned(),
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
                    .and_then(|node| return node.child_by_field_name("type"))
                    .is_some_and(|type_node| {
                        return self
                            .resolve_path(&ctx, type_node)
                            .iter()
                            .any(|res| return self.def(res) == Some(target));
                    });
                if matches {
                    found.push((ctx, impl_ref.start));
                }
            }
        }
        return found;
    }

    /// The type of an expression, as far as the light inference goes.
    fn infer(&self, ctx: &Ctx, node: Node<'_>) -> Ty {
        return self.infer_inner(ctx, node).unwrap_or(Ty::Unknown);
    }

    fn infer_inner(&self, ctx: &Ctx, node: Node<'_>) -> Option<Ty> {
        let _guard = match self.guard() {
            None => return None,
            Some(guard) => guard,
        };
        match node.kind() {
            "array_expression" => {
                let first = match parse::children(node).into_iter().next() {
                    None => return None,
                    Some(first) => first,
                };
                return Some(Ty::Array(Box::new(self.infer(ctx, first))));
            }
            "call_expression" => return self.call_type(ctx, node),
            "field_expression" => {
                let receiver = match self.value_type(ctx, node) {
                    None => return None,
                    Some(receiver) => receiver,
                };
                let field = match node.child_by_field_name("field") {
                    None => return None,
                    Some(field) => ctx.parsed.text_of(field),
                };
                let target = match self.members(&receiver, field, false).into_iter().next() {
                    None => return None,
                    Some(target) => target,
                };
                return self.field_type(&target, &receiver);
            }
            "identifier" => {
                let text = ctx.parsed.text_of(node);
                let target = match self.lookup(ctx, node, text, Ns::Any).into_iter().next() {
                    None => return None,
                    Some(target) => target,
                };
                return Some(self.ty_of_res(&target));
            }
            "index_expression" => {
                let array = match parse::children(node).into_iter().next() {
                    None => return None,
                    Some(array) => array,
                };
                return element_of(self.infer(ctx, array));
            }
            "parenthesized_expression" | "reference_expression" | "unary_expression" => {
                let inner = match parse::children(node).into_iter().last() {
                    None => return None,
                    Some(inner) => inner,
                };
                return Some(self.infer(ctx, inner));
            }
            "scoped_identifier" => {
                let target = match self.resolve_path(ctx, node).into_iter().next() {
                    None => return None,
                    Some(target) => target,
                };
                return Some(self.ty_of_res(&target));
            }
            "self" => return Some(self.self_type(ctx, node)),
            "struct_expression" => {
                return node
                    .child_by_field_name("name")
                    .and_then(|name| return self.resolve_path(ctx, name).into_iter().next())
                    .map(|target| return self.ty_of_res(&target));
            }
            _ => return None,
        }
    }

    /// The bindings, generic parameters and block items around a node.
    fn local_scope(&self, ctx: &Ctx, node: Node<'_>, name: &str, ns: Ns) -> Vec<Res> {
        let mut child = node;
        let mut current = node.parent();
        while let Some(scope) = current {
            let in_body = |field: &str| return scope.child_by_field_name(field) == Some(child);
            let found: Vec<Res> = match scope.kind() {
                "block" => self.block_scope(ctx, scope, node, name, ns),
                "closure_expression" if ns == Ns::Any => {
                    parameters_binding(ctx, scope.child_by_field_name("parameters"), name)
                        .map_or_default(|found| vec![local(ctx, found)])
                }
                "for_expression" if ns == Ns::Any && in_body("body") => scope
                    .child_by_field_name("pattern")
                    .and_then(|pattern| return pattern_binding(ctx, pattern, name))
                    .map_or_default(|found| vec![local(ctx, found)]),
                "function_item" | "function_signature_item" => {
                    let mut found = Vec::new();
                    if ns == Ns::Any && !in_body("parameters") {
                        found.extend(
                            parameters_binding(ctx, scope.child_by_field_name("parameters"), name)
                                .map(|n| return local(ctx, n)),
                        );
                    }
                    if found.is_empty() {
                        found.extend(generic_param(ctx, scope, name).map(|n| return local(ctx, n)));
                    }
                    found
                }
                "if_expression" | "while_expression"
                    if ns == Ns::Any && (in_body("consequence") || in_body("body")) =>
                {
                    scope
                        .child_by_field_name("condition")
                        .and_then(|condition| return condition_binding(ctx, condition, name))
                        .map_or_default(|found| vec![local(ctx, found)])
                }
                "enum_item" | "impl_item" | "struct_item" | "trait_item" | "type_item"
                | "union_item" => {
                    generic_param(ctx, scope, name).map_or_default(|n| vec![local(ctx, n)])
                }
                "match_arm" if ns == Ns::Any && !in_body("pattern") => scope
                    .child_by_field_name("pattern")
                    .and_then(|pattern| return pattern_binding(ctx, pattern, name))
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
        return Vec::new();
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
        let mut in_module = match self.module_at(ctx, node) {
            None => Vec::new(),
            Some(module) => self.lookup_in_module(ctx.src, module, name),
        };
        if in_module.is_empty() {
            in_module.extend(self.crate_res(ctx.src, name));
        }
        return in_module;
    }

    /// A name in a module: its items, then its `use` items, then its globs.
    /// Each pair of a module and a name is computed once in a request. A pair that is in
    /// progress gives nothing: it stops the cycles of `use` paths.
    fn lookup_in_module(&self, src: Src, module: ModId, name: &str) -> Vec<Res> {
        let key = (src, module, name.to_owned());
        match self.lookups.borrow().get(&key) {
            None => {}
            Some(done) => return done.clone().unwrap_or_default(),
        }
        self.lookups.borrow_mut().insert(key.clone(), None);
        let found = self.lookup_through_globs(src, module, name, &mut HashSet::new());
        self.lookups.borrow_mut().insert(key, Some(found.clone()));
        return found;
    }

    /// The walk of a lookup through the globs. `seen` has the modules of the walk: a cycle of
    /// globs stops there. Only the full walk is kept: a part of a cycle misses names.
    fn lookup_through_globs(
        &self,
        src: Src,
        module: ModId,
        name: &str,
        seen: &mut HashSet<(Src, ModId)>,
    ) -> Vec<Res> {
        if !seen.insert((src, module)) {
            return Vec::new();
        }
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
            .filter(|decl| {
                return decl.kind.is_item() && !decl.in_block && decl.module == module;
            })
            .map(|decl| {
                let child = (decl.kind == Kind::Mod)
                    .then(|| return child_module(&index, module, name))
                    .flatten();
                return child.map_or(Res::Item(src, *decl), |found| {
                    return Res::Module(src, found);
                });
            })
            .collect();
        if found.is_empty() {
            found.extend(
                child_module(&index, module, name).map(|child| return Res::Module(src, child)),
            );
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
        for entry in info.uses.iter().filter(|entry| {
            return entry
                .alias
                .is_some_and(|alias| return index.text(alias) == name);
        }) {
            let path: Vec<String> = entry
                .path
                .iter()
                .map(|segment| return index.text(*segment).to_owned())
                .collect();
            found.extend(self.resolve_segments(src, module, &path));
        }
        if !found.is_empty() {
            return found;
        }
        for entry in info
            .uses
            .iter()
            .filter(|entry| return entry.alias.is_none())
        {
            let path: Vec<String> = entry
                .path
                .iter()
                .map(|segment| return index.text(*segment).to_owned())
                .collect();
            for target in self.resolve_segments(src, module, &path) {
                match target {
                    Res::Module(target_src, target_module) => {
                        found.extend(self.lookup_through_globs(
                            target_src,
                            target_module,
                            name,
                            seen,
                        ));
                    }
                    Res::Item(_, decl) if decl.kind == Kind::Enum => {
                        found.extend(self.variants(target, name));
                    }
                    Res::Item(..) | Res::Local(_) => {}
                }
            }
        }
        return found;
    }

    /// The `macro_rules!` of a name. The macros of the same crate come first.
    fn macros(&self, ctx: &Ctx, node: Node<'_>, name: &str) -> Vec<Res> {
        let index = match self.world.index(ctx.src) {
            None => return Vec::new(),
            Some(index) => index,
        };
        let crate_id = self
            .module_at(ctx, node)
            .and_then(|module| return index.module(module))
            .map(|module| return module.crate_id);
        let all: Vec<Decl> = index
            .decls_named(name)
            .iter()
            .filter(|decl| return decl.kind == Kind::Macro)
            .copied()
            .collect();
        let same: Vec<Res> = all
            .iter()
            .filter(|decl| {
                return index
                    .module(decl.module)
                    .map(|module| return module.crate_id)
                    == crate_id;
            })
            .map(|decl| return Res::Item(ctx.src, *decl))
            .collect();
        if !same.is_empty() {
            return same;
        }
        return all
            .into_iter()
            .map(|decl| return Res::Item(ctx.src, decl))
            .collect();
    }

    /// The fields and the methods of a type, through its impls, traits, derives and `Deref`.
    fn members(&self, ty: &Ty, name: &str, call: bool) -> Vec<Res> {
        let _guard = match self.guard() {
            None => return Vec::new(),
            Some(guard) => guard,
        };
        match ty {
            Ty::Adt(adt) => return self.adt_members(adt.item, ty, name, call),
            Ty::Array(_) | Ty::Unknown => return Vec::new(),
            Ty::Bounds(traits) => {
                let mut seen = HashSet::new();
                return traits
                    .iter()
                    .flat_map(|item| return self.trait_items(*item, name, &mut seen))
                    .collect();
            }
        }
    }

    /// The module of a node: the module of its file, then the inline modules around it.
    fn module_at(&self, ctx: &Ctx, node: Node<'_>) -> Option<ModId> {
        let index = match self.world.index(ctx.src) {
            None => return None,
            Some(index) => index,
        };
        let mut module = match index.module_of(ctx.file) {
            None => return None,
            Some(module) => module,
        };
        let mut names = Vec::new();
        let mut current = node.parent();
        while let Some(scope) = current {
            if scope.kind() == "mod_item" && scope.child_by_field_name("body").is_some() {
                names.extend(item_name(ctx, scope));
            }
            current = scope.parent();
        }
        for name in names.iter().rev() {
            module = match child_module(&index, module, name) {
                None => return None,
                Some(child) => child,
            };
        }
        return Some(module);
    }

    /// The `mod` item that declares a module.
    fn module_decl(&self, src: Src, module: ModId) -> Option<Def> {
        let index = match self.world.index(src) {
            None => return None,
            Some(index) => index,
        };
        let info = match index.module(module) {
            None => return None,
            Some(info) => info,
        };
        let parent = match info.parent {
            None => return None,
            Some(parent) => parent,
        };
        let decl = match index
            .decls_named(index.text(info.name))
            .iter()
            .find(|decl| return decl.kind == Kind::Mod && decl.module == parent)
            .copied()
        {
            None => return None,
            Some(decl) => decl,
        };
        return self.def(&Res::Item(src, decl));
    }

    /// The trait of a trait item.
    fn owner_trait(&self, item: &Res) -> Option<Res> {
        let def = match self.def(item) {
            None => return None,
            Some(def) => def,
        };
        let ctx = match self.ctx(def.src, def.file) {
            None => return None,
            Some(ctx) => ctx,
        };
        let mut current = name_node(&ctx, def.start, def.end).and_then(|node| return node.parent());
        while let Some(node) = current {
            if node.kind() == "trait_item" {
                return node
                    .child_by_field_name("name")
                    .map(|name| return self.decl_res(&ctx, name));
            }
            current = node.parent();
        }
        return None;
    }

    /// A segment after a resolved prefix: a module item, a variant or an associated item.
    fn path_child(&self, parent: &Res, name: &str) -> Vec<Res> {
        let _guard = match self.guard() {
            None => return Vec::new(),
            Some(guard) => guard,
        };
        match parent {
            Res::Item(_, decl) => match decl.kind {
                Kind::Const
                | Kind::Field
                | Kind::Fn
                | Kind::Macro
                | Kind::Method
                | Kind::Mod
                | Kind::Static
                | Kind::Variant => return Vec::new(),
                Kind::Enum => {
                    let variants = self.variants(*parent, name);
                    if !variants.is_empty() {
                        return variants;
                    }
                    return self.members(&self.ty_of_res(parent), name, true);
                }
                Kind::Struct | Kind::Trait | Kind::TypeAlias | Kind::Union => {
                    return self.members(&self.ty_of_res(parent), name, true);
                }
            },
            Res::Local(_) => return self.members(&self.ty_of_res(parent), name, true),
            Res::Module(src, module) => return self.lookup_in_module(*src, *module, name),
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
        let ctx = match self.ctx(*src, decl.file) {
            None => return None,
            Some(ctx) => ctx,
        };
        let name_node = match name_node(&ctx, decl.start, decl.end) {
            None => return None,
            Some(name_node) => name_node,
        };
        let name = ctx.parsed.text_of(name_node);
        let owner = match name_node
            .parent()
            .and_then(|item| return item.parent())
            .and_then(|body| return body.parent())
        {
            None => return None,
            Some(owner) => owner,
        };
        let mut found = Vec::new();
        let trait_res = match owner.kind() {
            "impl_item" => {
                let trait_node = match owner.child_by_field_name("trait") {
                    None => return None,
                    Some(trait_node) => trait_node,
                };
                let traits = self.traits_of_type(&ctx, trait_node);
                for item in &traits {
                    found.extend(self.trait_items(*item, name, &mut HashSet::new()));
                }
                found
                    .first()
                    .and_then(|first| return self.owner_trait(first))
            }
            "trait_item" => Some(*res).and_then(|item| return self.owner_trait(&item)),
            _ => None,
        };
        match trait_res {
            None => {}
            Some(trait_res) => {
                found.extend(self.trait_impl_items(&trait_res, name));
            }
        }
        return Some(found);
    }

    fn resolve_node_inner(&self, ctx: &Ctx, node: Node<'_>) -> Option<Vec<Res>> {
        let _guard = match self.guard() {
            None => return None,
            Some(guard) => guard,
        };
        let text = ctx.parsed.text_of(node);
        let parent = match node.parent() {
            None => return None,
            Some(parent) => parent,
        };
        match self.declared_at(ctx, node, parent) {
            None => {}
            Some(found) => return Some(found),
        }
        let is_name = parent.child_by_field_name("name") == Some(node);
        let found = match parent.kind() {
            "field_expression" if parent.child_by_field_name("field") == Some(node) => {
                let call = parent.parent().is_some_and(|call| {
                    return call.kind() == "call_expression"
                        && call.child_by_field_name("function") == Some(parent);
                });
                let receiver = match self.value_type(ctx, parent) {
                    None => return None,
                    Some(receiver) => receiver,
                };
                let members = self.members(&receiver, text, call);
                if members.is_empty() && matches!(receiver, Ty::Unknown) {
                    return Some(self.by_name(ctx, node, text, &[Kind::Field, Kind::Method]));
                }
                members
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
                return parent
                    .child_by_field_name("path")
                    .map(|path| return self.resolve_path(ctx, path));
            }
            _ => {
                let ns = match parent.kind() {
                    "scoped_identifier" | "scoped_type_identifier" | "scoped_use_list" => Ns::Type,
                    _ => Ns::Any,
                };
                self.first_segment(ctx, node, ns)
            }
        };
        return Some(found);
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
                        .or_else(|| return inner.child_by_field_name("type")),
                    _ => Some(inner),
                };
                return target.map_or_default(|target| return self.resolve_path(ctx, target));
            }
            "crate" | "identifier" | "self" | "super" | "type_identifier" => {
                return self.first_segment(ctx, node, Ns::Type);
            }
            "generic_type" => match node.child_by_field_name("type") {
                None => return Vec::new(),
                Some(inner) => return self.resolve_path(ctx, inner),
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
                return parents
                    .iter()
                    .flat_map(|parent| return self.path_child(parent, name))
                    .collect();
            }
            _ => return Vec::new(),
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
        return current;
    }

    /// The type of an `impl` or a trait around a node, as a target.
    fn self_item(&self, ctx: &Ctx, node: Node<'_>) -> Option<Res> {
        let mut current = node.parent();
        while let Some(scope) = current {
            match scope.kind() {
                "impl_item" => {
                    let own = match scope.child_by_field_name("type") {
                        None => return None,
                        Some(own) => own,
                    };
                    return self.resolve_path(ctx, own).into_iter().next();
                }
                "trait_item" => {
                    return scope
                        .child_by_field_name("name")
                        .map(|name| return self.decl_res(ctx, name));
                }
                _ => current = scope.parent(),
            }
        }
        return None;
    }

    /// The type of `self` and `Self` at a node.
    fn self_type(&self, ctx: &Ctx, node: Node<'_>) -> Ty {
        let mut current = node.parent();
        while let Some(scope) = current {
            match scope.kind() {
                "impl_item" => {
                    return scope
                        .child_by_field_name("type")
                        .and_then(|type_node| {
                            return self.ty_from_type(ctx, type_node, &Subst::default());
                        })
                        .unwrap_or(Ty::Unknown);
                }
                "trait_item" => {
                    return match self.self_item(ctx, node) {
                        None | Some(Res::Local(_) | Res::Module(..)) => Ty::Unknown,
                        Some(Res::Item(src, decl)) => Ty::Bounds(vec![(src, decl)]),
                    };
                }
                _ => current = scope.parent(),
            }
        }
        return Ty::Unknown;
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
                .and_then(|literal| return literal.child_by_field_name("name")),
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
                Res::Item(..) | Res::Local(_) | Res::Module(..) => match self.ty_of_res(&res) {
                    Ty::Adt(adt) => Some(adt.item),
                    Ty::Array(_) | Ty::Bounds(_) | Ty::Unknown => None,
                },
            };
            found.extend(item.map_or_default(|item| return self.fields_of(item, name)));
        }
        return found;
    }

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
            .filter(|decl| return decl.trait_name.is_some())
        {
            let ctx = match self.ctx(src, decl.file) {
                None => continue,
                Some(ctx) => ctx,
            };
            let trait_node = declaration_node(&ctx, decl)
                .and_then(|node| return node.parent())
                .and_then(|node| return node.parent())
                .and_then(|owner| return owner.child_by_field_name("trait"));
            let trait_node = match trait_node {
                None => continue,
                Some(trait_node) => trait_node,
            };
            let same = self
                .resolve_path(&ctx, trait_node)
                .iter()
                .any(|res| return self.def(res) == Some(target));
            if same {
                found.push(Res::Item(src, *decl));
            }
        }
        return found;
    }

    /// The items of a trait, then of its supertraits.
    fn trait_items(&self, item: (Src, Decl), name: &str, seen: &mut HashSet<Def>) -> Vec<Res> {
        return self.trait_items_inner(item, name, seen).unwrap_or_default();
    }

    fn trait_items_inner(
        &self,
        item: (Src, Decl),
        name: &str,
        seen: &mut HashSet<Def>,
    ) -> Option<Vec<Res>> {
        let _guard = match self.guard() {
            None => return None,
            Some(guard) => guard,
        };
        let def = match self.def(&Res::Item(item.0, item.1)) {
            None => return None,
            Some(def) => def,
        };
        if !seen.insert(def) {
            return None;
        }
        let ctx = match self.ctx(item.0, item.1.file) {
            None => return None,
            Some(ctx) => ctx,
        };
        let node = match declaration_node(&ctx, &item.1) {
            None => return None,
            Some(node) => node,
        };
        match node.child_by_field_name("body") {
            None => {}
            Some(body) => {
                let found: Vec<Res> = parse::children(body)
                    .into_iter()
                    .filter(|child| {
                        return ITEMS.contains(&child.kind())
                            && item_name(&ctx, *child) == Some(name);
                    })
                    .filter_map(|child| return child.child_by_field_name("name"))
                    .map(|name_node| return self.decl_res(&ctx, name_node))
                    .collect();
                if !found.is_empty() {
                    return Some(found);
                }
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
        return Some(found);
    }

    /// The traits that a bound or a trait reference names.
    fn traits_of_type(&self, ctx: &Ctx, node: Node<'_>) -> Vec<(Src, Decl)> {
        return self
            .resolve_path(ctx, node)
            .into_iter()
            .filter_map(|res| match res {
                Res::Item(src, decl) if decl.kind == Kind::Trait => return Some((src, decl)),
                Res::Item(..) | Res::Local(_) | Res::Module(..) => return None,
            })
            .collect();
    }

    /// The type node of a field of a tuple struct or variant.
    fn tuple_field(&self, item: (Src, Decl), position: usize) -> Option<Res> {
        let ctx = match self.ctx(item.0, item.1.file) {
            None => return None,
            Some(ctx) => ctx,
        };
        let node = match declaration_node(&ctx, &item.1) {
            None => return None,
            Some(node) => node,
        };
        let body = match node.child_by_field_name("body") {
            None => return None,
            Some(body) => body,
        };
        if body.kind() != "ordered_field_declaration_list" {
            return None;
        }
        let mut cursor = body.walk();
        return body
            .children_by_field_name("type", &mut cursor)
            .nth(position)
            .map(|field| return local(&ctx, field));
    }

    /// The type that a type node names.
    fn ty_from_type(&self, ctx: &Ctx, node: Node<'_>, subst: &Subst) -> Option<Ty> {
        let _guard = match self.guard() {
            None => return None,
            Some(guard) => guard,
        };
        match node.kind() {
            "abstract_type" | "dynamic_type" => {
                return node
                    .child_by_field_name("trait")
                    .map(|bound| return Ty::Bounds(self.traits_of_type(ctx, bound)));
            }
            "array_type" => {
                return node.child_by_field_name("element").map(|element| {
                    let ty = self.ty_from_type(ctx, element, subst);
                    return Ty::Array(Box::new(ty.unwrap_or(Ty::Unknown)));
                });
            }
            "generic_type" => {
                let base = match node
                    .child_by_field_name("type")
                    .and_then(|inner| return self.ty_from_type(ctx, inner, subst))
                {
                    None => return None,
                    Some(base) => base,
                };
                let item = match base {
                    Ty::Adt(adt) => adt.item,
                    Ty::Array(_) | Ty::Bounds(_) | Ty::Unknown => return Some(base),
                };
                let args = node
                    .child_by_field_name("type_arguments")
                    .map_or_default(parse::children)
                    .into_iter()
                    .filter(|arg| return arg.kind() != "lifetime")
                    .map(|arg| return self.ty_from_type(ctx, arg, subst).unwrap_or(Ty::Unknown))
                    .collect();
                return Some(Ty::Adt(Adt { args, item }));
            }
            "identifier" | "type_identifier" => {
                let text = ctx.parsed.text_of(node);
                match subst.params.iter().find(|(name, _)| return name == text) {
                    None => {}
                    Some((_, ty)) => return Some(ty.clone()),
                }
                if text == "Self" {
                    return Some(
                        subst
                            .self_ty
                            .clone()
                            .unwrap_or_else(|| return self.self_type(ctx, node)),
                    );
                }
                let target = match self.resolve_path(ctx, node).into_iter().next() {
                    None => return None,
                    Some(target) => target,
                };
                return Some(self.ty_of_res(&target));
            }
            "pointer_type" | "reference_type" => {
                let inner = match node.child_by_field_name("type") {
                    None => return None,
                    Some(inner) => inner,
                };
                return self.ty_from_type(ctx, inner, subst);
            }
            "scoped_identifier" | "scoped_type_identifier" => {
                let target = match self.resolve_path(ctx, node).into_iter().next() {
                    None => return None,
                    Some(target) => target,
                };
                return Some(self.ty_of_res(&target));
            }
            _ => return None,
        }
    }

    /// The type of the field that a field pattern binds. `child` is the bound pattern.
    fn ty_of_field_pattern(&self, ctx: &Ctx, pattern: Node<'_>, child: Node<'_>) -> Option<Ty> {
        let name = pattern.child_by_field_name("name").unwrap_or(child);
        let field = match self
            .struct_field(ctx, pattern, ctx.parsed.text_of(name))
            .into_iter()
            .next()
        {
            None => return None,
            Some(field) => field,
        };
        return self.field_type(&field, &Ty::Unknown);
    }

    fn ty_of_item(&self, src: Src, decl: Decl) -> Option<Ty> {
        match decl.kind {
            Kind::Const | Kind::Static | Kind::TypeAlias => {
                let ctx = match self.ctx(src, decl.file) {
                    None => return None,
                    Some(ctx) => ctx,
                };
                let node = match declaration_node(&ctx, &decl)
                    .and_then(|item| return item.child_by_field_name("type"))
                {
                    None => return None,
                    Some(node) => node,
                };
                return self.ty_from_type(&ctx, node, &Subst::default());
            }
            Kind::Enum | Kind::Struct | Kind::Union => {
                return Some(Ty::Adt(Adt {
                    args: Vec::new(),
                    item: (src, decl),
                }));
            }
            Kind::Field | Kind::Fn | Kind::Macro | Kind::Method | Kind::Mod => return None,
            Kind::Trait => return Some(Ty::Bounds(vec![(src, decl)])),
            Kind::Variant => {
                let index = match self.world.index(src) {
                    None => return None,
                    Some(index) => index,
                };
                let owner = match decl.owner {
                    None => return None,
                    Some(owner) => index.text(owner),
                };
                let ctx = match self.ctx(src, decl.file) {
                    None => return None,
                    Some(ctx) => ctx,
                };
                return index
                    .decls_named(owner)
                    .iter()
                    .find(|item| return item.kind == Kind::Enum && is_member(&ctx, item, &decl))
                    .map(|item| {
                        return Ty::Adt(Adt {
                            args: Vec::new(),
                            item: (src, *item),
                        });
                    });
            }
        }
    }

    /// The type of a binding or of a generic parameter.
    fn ty_of_local(&self, def: Def) -> Option<Ty> {
        let ctx = match self.ctx(def.src, def.file) {
            None => return None,
            Some(ctx) => ctx,
        };
        let node = match name_node(&ctx, def.start, def.end) {
            None => return None,
            Some(node) => node,
        };
        let parent = match node.parent() {
            None => return None,
            Some(parent) => parent,
        };
        if parent.kind() == "type_parameter" {
            return Some(self.generic_bounds(&ctx, parent));
        }
        let mut child = node;
        let mut current = Some(parent);
        while let Some(scope) = current {
            match scope.kind() {
                "captured_pattern" | "mut_pattern" | "or_pattern" | "reference_pattern" => {}
                "field_pattern" => return self.ty_of_field_pattern(&ctx, scope, child),
                "for_expression" => return self.value_type(&ctx, scope).and_then(element_of),
                "let_condition" => return self.value_type(&ctx, scope),
                "let_declaration" => {
                    match scope.child_by_field_name("type") {
                        None => {}
                        Some(type_node) => {
                            return self.ty_from_type(&ctx, type_node, &Subst::default());
                        }
                    }
                    return self.value_type(&ctx, scope);
                }
                "parameter" => {
                    let type_node = match scope.child_by_field_name("type") {
                        None => return None,
                        Some(type_node) => type_node,
                    };
                    return self.ty_from_type(&ctx, type_node, &Subst::default());
                }
                "tuple_struct_pattern" => return self.ty_of_tuple_pattern(&ctx, scope, child),
                _ => return None,
            }
            child = scope;
            current = scope.parent();
        }
        return None;
    }

    /// The type of the tuple field at the place of `child` in a tuple struct pattern.
    fn ty_of_tuple_pattern(&self, ctx: &Ctx, pattern: Node<'_>, child: Node<'_>) -> Option<Ty> {
        let type_node = match pattern.child_by_field_name("type") {
            None => return None,
            Some(type_node) => type_node,
        };
        let position = match parse::children(pattern)
            .into_iter()
            .filter(|part| return *part != type_node)
            .position(|part| return part == child)
        {
            None => return None,
            Some(position) => position,
        };
        let field = match self
            .resolve_path(ctx, type_node)
            .into_iter()
            .find_map(|res| match res {
                Res::Item(src, decl) => return self.tuple_field((src, decl), position),
                Res::Local(_) | Res::Module(..) => return None,
            }) {
            None => return None,
            Some(field) => field,
        };
        return self.field_type(&field, &Ty::Unknown);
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
        return parts
            .into_iter()
            .filter(|(alias, _)| return alias.as_deref() == Some(name))
            .flat_map(|(_, path)| return self.resolve_segments(ctx.src, module, &path))
            .collect();
    }

    /// The type of the `value` of a node.
    fn value_type(&self, ctx: &Ctx, node: Node<'_>) -> Option<Ty> {
        return node
            .child_by_field_name("value")
            .map(|value| return self.infer(ctx, value));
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
        let ctx = match self.ctx(src, decl.file) {
            None => return Vec::new(),
            Some(ctx) => ctx,
        };
        return index
            .decls_named(name)
            .iter()
            .filter(|variant| {
                return variant.kind == Kind::Variant
                    && variant.owner == Some(decl.name)
                    && is_member(&ctx, &decl, variant);
            })
            .map(|variant| return Res::Item(src, *variant))
            .collect();
    }
}

/// A type, as far as the resolver knows it.
#[derive(Clone, Debug)]
pub enum Ty {
    Adt(Adt),
    Array(Box<Self>),
    /// A generic parameter, a trait object or `impl Trait`: only the traits are known.
    Bounds(Vec<(Src, Decl)>),
    Unknown,
}

/// Decrements the depth of the resolver when a step ends.
struct Guard<'depth>(&'depth Cell<u32>);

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
        let node = match root.descendant_for_byte_range(at, at) {
            None => return None,
            Some(node) => node,
        };
        let kind = node.kind();
        if parse::is_identifier(kind) || matches!(kind, "crate" | "self" | "super") {
            return Some(node);
        }
        if kind == "integer_literal"
            && node
                .parent()
                .is_some_and(|parent| return parent.kind() == "field_expression")
        {
            return Some(node);
        }
    }
    return None;
}

/// The node of a name range.
#[must_use]
pub fn name_node(ctx: &Ctx, start: u32, end: u32) -> Option<Node<'_>> {
    return ctx
        .parsed
        .tree
        .root_node()
        .descendant_for_byte_range(to_usize(start), to_usize(end));
}

fn child_module(index: &index::Index, module: ModId, name: &str) -> Option<ModId> {
    let parent = match index.module(module) {
        None => return None,
        Some(parent) => parent,
    };
    return parent.children.iter().copied().find(|child| {
        return index
            .module(*child)
            .is_some_and(|info| return index.text(info.name) == name);
    });
}

/// A binding of the `let` conditions of an `if` or a `while`.
fn condition_binding<'tree>(ctx: &Ctx, condition: Node<'tree>, name: &str) -> Option<Node<'tree>> {
    match condition.kind() {
        "let_chain" => {
            return parse::children(condition)
                .into_iter()
                .filter_map(|part| return condition_binding(ctx, part, name))
                .next_back();
        }
        "let_condition" => {
            let pattern = match condition.child_by_field_name("pattern") {
                None => return None,
                Some(pattern) => pattern,
            };
            return pattern_binding(ctx, pattern, name);
        }
        _ => return None,
    }
}

/// The item of a declaration: the parent of its name.
fn declaration_node<'ctx>(ctx: &'ctx Ctx, decl: &Decl) -> Option<Node<'ctx>> {
    let name = match name_node(ctx, decl.start, decl.end) {
        None => return None,
        Some(name) => name,
    };
    return name.parent();
}

/// The type of the elements of an array.
fn element_of(ty: Ty) -> Option<Ty> {
    match ty {
        Ty::Adt(_) | Ty::Bounds(_) | Ty::Unknown => return None,
        Ty::Array(element) => return Some(*element),
    }
}

/// The macros of a crate, for a path from its root: `#[macro_export]` puts them there.
fn exported_macros(index: &index::Index, src: Src, module: ModId, name: &str) -> Vec<Res> {
    let info = match index.module(module) {
        Some(info) if info.parent.is_none() => info,
        Some(_) | None => return Vec::new(),
    };
    return index
        .decls_named(name)
        .iter()
        .filter(|decl| return decl.kind == Kind::Macro)
        .filter(|decl| {
            return index
                .module(decl.module)
                .is_some_and(|other| return other.crate_id == info.crate_id);
        })
        .map(|decl| return Res::Item(src, *decl))
        .collect();
}

/// The generic parameters of an item, with the arguments of a type.
fn generic_args(ctx: &Ctx, item: Node<'_>, ty: &Ty) -> Vec<(String, Ty)> {
    let args = match ty {
        Ty::Adt(adt) => &adt.args,
        Ty::Array(_) | Ty::Bounds(_) | Ty::Unknown => return Vec::new(),
    };
    let params = match item.child_by_field_name("type_parameters") {
        None => return Vec::new(),
        Some(params) => params,
    };
    return parse::children(params)
        .into_iter()
        .filter(|param| return param.kind() == "type_parameter")
        .filter_map(|param| return param.child_by_field_name("name"))
        .zip(args.iter())
        .map(|(name, arg)| return (ctx.parsed.text_of(name).to_owned(), arg.clone()))
        .collect();
}

/// A generic parameter of an item.
fn generic_param<'tree>(ctx: &Ctx, item: Node<'tree>, name: &str) -> Option<Node<'tree>> {
    return item
        .child_by_field_name("type_parameters")
        .map_or_default(parse::children)
        .into_iter()
        .filter_map(|param| return param.child_by_field_name("name"))
        .find(|param| return ctx.parsed.text_of(*param) == name);
}

/// The arguments of the type of an impl: `impl<T> W<T>` maps `T` to the argument of `W`.
fn impl_args(ctx: &Ctx, owner: Node<'_>, self_ty: &Ty) -> Vec<(String, Ty)> {
    let args = match self_ty {
        Ty::Adt(adt) => &adt.args,
        Ty::Array(_) | Ty::Bounds(_) | Ty::Unknown => return Vec::new(),
    };
    let arguments = owner
        .child_by_field_name("type")
        .and_then(|type_node| return type_node.child_by_field_name("type_arguments"));
    let arguments = match arguments {
        None => return Vec::new(),
        Some(arguments) => arguments,
    };
    return parse::children(arguments)
        .into_iter()
        .filter(|arg| return arg.kind() != "lifetime")
        .zip(args.iter())
        .filter(|(arg, _)| return arg.kind() == "type_identifier")
        .map(|(arg, ty)| return (ctx.parsed.text_of(arg).to_owned(), ty.clone()))
        .collect();
}

/// The `impl` item that starts at a byte offset.
fn impl_at(ctx: &Ctx, start: u32) -> Option<Node<'_>> {
    let mut current = name_node(ctx, start, start);
    while let Some(node) = current {
        if node.kind() == "impl_item" && node.start_byte() == to_usize(start) {
            return Some(node);
        }
        current = node.parent();
    }
    return None;
}

/// True when the outermost function or constant around a node also holds a declaration.
fn in_same_function(ctx: &Ctx, node: Node<'_>, decl: &Decl) -> bool {
    let mut outermost = None;
    let mut current = node.parent();
    while let Some(scope) = current {
        if matches!(scope.kind(), "const_item" | "function_item" | "static_item") {
            outermost = Some(scope);
        }
        current = scope.parent();
    }
    return decl.file == ctx.file
        && outermost
            .is_some_and(|scope| return scope.byte_range().contains(&to_usize(decl.start)));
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
    return false;
}

/// True when a declaration is in the text of an item: two blocks can have the same names.
fn is_member(ctx: &Ctx, item: &Decl, member: &Decl) -> bool {
    return member.file == item.file
        && declaration_node(ctx, item)
            .is_some_and(|node| return node.byte_range().contains(&to_usize(member.start)));
}

fn item_name<'ctx>(ctx: &'ctx Ctx, item: Node<'_>) -> Option<&'ctx str> {
    return item
        .child_by_field_name("name")
        .map(|name| return ctx.parsed.text_of(name));
}

/// A local target: the range of a node in the file of the context.
fn local(ctx: &Ctx, node: Node<'_>) -> Res {
    return Res::Local(Def {
        end: to_u32(node.end_byte()),
        file: ctx.file,
        src: ctx.src,
        start: to_u32(node.start_byte()),
    });
}

/// The largest node with the same range: a tuple field type `W<T>` and not `W`.
fn outermost_at(node: Node<'_>, def: Def) -> Node<'_> {
    let mut current = node;
    while let Some(parent) = current.parent() {
        if parent.start_byte() != to_usize(def.start) || parent.end_byte() != to_usize(def.end) {
            break;
        }
        current = parent;
    }
    return current;
}

/// A binding of the parameters of a function or a closure.
fn parameters_binding<'tree>(
    ctx: &Ctx,
    parameters: Option<Node<'tree>>,
    name: &str,
) -> Option<Node<'tree>> {
    return parameters
        .map_or_default(parse::children)
        .into_iter()
        .find_map(|param| match param.kind() {
            "parameter" => {
                let pattern = match param.child_by_field_name("pattern") {
                    None => return None,
                    Some(pattern) => pattern,
                };
                return pattern_binding(ctx, pattern, name);
            }
            _ => return pattern_binding(ctx, param, name),
        });
}

/// The identifier of a pattern that binds a name.
fn pattern_binding<'tree>(ctx: &Ctx, pattern: Node<'tree>, name: &str) -> Option<Node<'tree>> {
    let kind = pattern.kind();
    if matches!(kind, "identifier" | "shorthand_field_identifier") {
        let text = ctx.parsed.text_of(pattern);
        return (text == name && !text.starts_with(char::is_uppercase)).then_some(pattern);
    }
    if kind == "match_pattern" {
        let condition = pattern.child_by_field_name("condition");
        return parse::children(pattern)
            .into_iter()
            .filter(|child| return Some(*child) != condition)
            .find_map(|child| return pattern_binding(ctx, child, name));
    }
    if !PATTERNS.contains(&kind) {
        return None;
    }
    let type_node = pattern.child_by_field_name("type");
    return parse::children(pattern)
        .into_iter()
        .filter(|child| return Some(*child) != type_node)
        .find_map(|child| match child.kind() {
            "field_identifier" => return None,
            _ => return pattern_binding(ctx, child, name),
        });
}

/// The module that `crate`, `self` or `super` names.
fn special_module(index: &index::Index, module: ModId, keyword: &str) -> Option<ModId> {
    match keyword {
        "crate" => {
            let mut current = module;
            loop {
                match index.module(current) {
                    None => return None,
                    Some(info) => match info.parent {
                        None => return Some(current),
                        Some(parent) => current = parent,
                    },
                }
            }
        }
        "self" => return Some(module),
        "super" => {
            let info = match index.module(module) {
                None => return None,
                Some(info) => info,
            };
            return info.parent;
        }
        _ => return None,
    }
}

/// The path before a name in a `use` tree: `use a::{b, c::d}` gives `a` for `b` and for `c`.
/// `None` outside a `use` tree, and for the later segments of a scoped path.
fn use_prefix(ctx: &Ctx, node: Node<'_>) -> Option<Vec<String>> {
    let parent = match node.parent() {
        None => return None,
        Some(parent) => parent,
    };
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
    return None;
}
