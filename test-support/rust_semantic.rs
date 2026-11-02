//! Syntax-aware facts for architecture tests.
//!
//! These guards deliberately ignore comments, whitespace, and string literals. They do not try to
//! replace rustc name resolution; instead they answer the structural questions used by ownership
//! tests (declared fields, impl methods, type paths, and calls) without brittle source substrings.

use std::collections::BTreeSet;

use syn::{
    visit::{self, Visit},
    ExprCall, ExprMethodCall, File, ImplItem, Item, ItemFn, ItemImpl, ItemStruct, Macro, Path,
    Type, TypePath, UseTree,
};

pub(crate) struct RustFacts {
    file: File,
}

impl RustFacts {
    pub(crate) fn parse(source: &str) -> Self {
        Self {
            file: syn::parse_file(source).expect("parse Rust source for semantic ownership guard"),
        }
    }

    pub(crate) fn has_struct(&self, name: &str) -> bool {
        self.struct_item(name).is_some()
    }

    pub(crate) fn struct_field_count(&self, owner: &str) -> usize {
        self.struct_item(owner)
            .map(|item| item.fields.len())
            .unwrap_or_default()
    }

    pub(crate) fn struct_has_field(&self, owner: &str, field: &str) -> bool {
        self.struct_item(owner).is_some_and(|item| {
            item.fields
                .iter()
                .any(|candidate| candidate.ident.as_ref().is_some_and(|ident| ident == field))
        })
    }

    pub(crate) fn struct_has_public_field(&self, owner: &str, field: &str) -> bool {
        self.struct_item(owner).is_some_and(|item| {
            item.fields.iter().any(|candidate| {
                candidate.ident.as_ref().is_some_and(|ident| ident == field)
                    && matches!(candidate.vis, syn::Visibility::Public(_))
            })
        })
    }

    pub(crate) fn struct_field_type_contains(
        &self,
        owner: &str,
        field: &str,
        type_name: &str,
    ) -> bool {
        self.struct_item(owner)
            .and_then(|item| {
                item.fields
                    .iter()
                    .find(|candidate| candidate.ident.as_ref().is_some_and(|ident| ident == field))
            })
            .is_some_and(|field| type_contains(&field.ty, type_name))
    }

    pub(crate) fn public_struct_field_type_contains(
        &self,
        owner: &str,
        field: &str,
        type_name: &str,
    ) -> bool {
        self.struct_item(owner)
            .and_then(|item| {
                item.fields.iter().find(|candidate| {
                    candidate.ident.as_ref().is_some_and(|ident| ident == field)
                        && matches!(candidate.vis, syn::Visibility::Public(_))
                })
            })
            .is_some_and(|field| type_contains(&field.ty, type_name))
    }

    pub(crate) fn struct_contains_type(&self, owner: &str, type_name: &str) -> bool {
        self.struct_item(owner).is_some_and(|item| {
            item.fields
                .iter()
                .any(|field| type_contains(&field.ty, type_name))
        })
    }

    pub(crate) fn contains_type(&self, name: &str) -> bool {
        let mut visitor = TypeNameVisitor::new(name);
        visitor.visit_file(&self.file);
        visitor.found
    }

    pub(crate) fn has_method_call(&self, name: &str) -> bool {
        let mut visitor = CallVisitor::new(name);
        visitor.visit_file(&self.file);
        visitor.method
    }

    pub(crate) fn has_function_call(&self, name: &str) -> bool {
        let mut visitor = CallVisitor::new(name);
        visitor.visit_file(&self.file);
        visitor.function
    }

    pub(crate) fn has_function(&self, name: &str) -> bool {
        self.file
            .items
            .iter()
            .any(|item| matches!(item, Item::Fn(ItemFn { sig, .. }) if sig.ident == name))
    }

    pub(crate) fn has_enum(&self, name: &str) -> bool {
        self.file
            .items
            .iter()
            .any(|item| matches!(item, Item::Enum(item) if item.ident == name))
    }

    pub(crate) fn has_exported_method_prefix(&self, prefix: &str) -> bool {
        self.file.items.iter().any(|item| match item {
            Item::Impl(item) => item.items.iter().any(|candidate| {
                matches!(candidate, ImplItem::Fn(function)
                    if !matches!(function.vis, syn::Visibility::Inherited)
                        && function.sig.ident.to_string().starts_with(prefix))
            }),
            Item::Fn(function) => {
                !matches!(function.vis, syn::Visibility::Inherited)
                    && function.sig.ident.to_string().starts_with(prefix)
            }
            _ => false,
        })
    }

    pub(crate) fn has_exported_field_type(&self, type_name: &str) -> bool {
        self.file.items.iter().any(|item| match item {
            Item::Struct(item) => item.fields.iter().any(|field| {
                !matches!(field.vis, syn::Visibility::Inherited)
                    && type_contains(&field.ty, type_name)
            }),
            _ => false,
        })
    }

    pub(crate) fn uses_path(&self, expected: &[&str]) -> bool {
        self.file.items.iter().any(|item| match item {
            Item::Use(item) => use_tree_contains(&item.tree, expected, &mut Vec::new()),
            _ => false,
        })
    }

    pub(crate) fn references_identifier(&self, name: &str) -> bool {
        let mut visitor = IdentifierReferenceVisitor { name, found: false };
        visitor.visit_file(&self.file);
        visitor.found
    }

    pub(crate) fn has_attribute(&self, name: &str) -> bool {
        let mut visitor = AttributeVisitor { name, found: false };
        visitor.visit_file(&self.file);
        visitor.found
    }

    pub(crate) fn has_macro_invocation(&self, name: &str) -> bool {
        let mut visitor = MacroVisitor { name, found: false };
        visitor.visit_file(&self.file);
        visitor.found
    }

    pub(crate) fn has_impl_method(&self, owner: &str, method: &str) -> bool {
        self.impl_items(owner).any(|item| {
            item.items.iter().any(
                |candidate| matches!(candidate, ImplItem::Fn(function) if function.sig.ident == method),
            )
        })
    }

    pub(crate) fn impl_contains_type(&self, owner: &str, type_name: &str) -> bool {
        self.impl_items(owner).any(|item| {
            let mut visitor = TypeNameVisitor::new(type_name);
            visitor.visit_item_impl(item);
            visitor.found
        })
    }

    pub(crate) fn impl_has_call(&self, owner: &str, call: &str) -> bool {
        self.impl_items(owner).any(|item| {
            let mut visitor = CallVisitor::new(call);
            visitor.visit_item_impl(item);
            visitor.function || visitor.method
        })
    }

    pub(crate) fn identifiers(&self) -> BTreeSet<String> {
        let mut visitor = IdentifierVisitor::default();
        visitor.visit_file(&self.file);
        visitor.identifiers
    }

    fn struct_item(&self, name: &str) -> Option<&ItemStruct> {
        self.file.items.iter().find_map(|item| match item {
            Item::Struct(item) if item.ident == name => Some(item),
            _ => None,
        })
    }

    fn impl_items<'a>(&'a self, owner: &'a str) -> impl Iterator<Item = &'a ItemImpl> + 'a {
        self.file.items.iter().filter_map(move |item| match item {
            Item::Impl(item) if type_contains(item.self_ty.as_ref(), owner) => Some(item),
            _ => None,
        })
    }
}

fn path_contains(path: &Path, name: &str) -> bool {
    path.segments.iter().any(|segment| segment.ident == name)
}

fn type_contains(ty: &Type, name: &str) -> bool {
    let mut visitor = TypeNameVisitor::new(name);
    visitor.visit_type(ty);
    visitor.found
}

fn use_tree_contains(tree: &UseTree, expected: &[&str], prefix: &mut Vec<String>) -> bool {
    let matches = |prefix: &[String]| {
        prefix.len() >= expected.len()
            && prefix
                .iter()
                .zip(expected)
                .all(|(actual, expected)| actual == expected)
    };
    match tree {
        UseTree::Path(path) => {
            prefix.push(path.ident.to_string());
            let found = use_tree_contains(&path.tree, expected, prefix);
            prefix.pop();
            found
        }
        UseTree::Name(name) => {
            prefix.push(name.ident.to_string());
            let found = matches(prefix);
            prefix.pop();
            found
        }
        UseTree::Rename(rename) => {
            prefix.push(rename.ident.to_string());
            let found = matches(prefix);
            prefix.pop();
            found
        }
        UseTree::Glob(_) => matches(prefix),
        UseTree::Group(group) => group
            .items
            .iter()
            .any(|tree| use_tree_contains(tree, expected, prefix)),
    }
}

struct TypeNameVisitor<'a> {
    name: &'a str,
    found: bool,
}

impl<'a> TypeNameVisitor<'a> {
    fn new(name: &'a str) -> Self {
        Self { name, found: false }
    }
}

impl<'ast> Visit<'ast> for TypeNameVisitor<'_> {
    fn visit_type_path(&mut self, node: &'ast TypePath) {
        self.found |= path_contains(&node.path, self.name);
        visit::visit_type_path(self, node);
    }
}

struct CallVisitor<'a> {
    name: &'a str,
    method: bool,
    function: bool,
}

impl<'a> CallVisitor<'a> {
    fn new(name: &'a str) -> Self {
        Self {
            name,
            method: false,
            function: false,
        }
    }
}

impl<'ast> Visit<'ast> for CallVisitor<'_> {
    fn visit_expr_method_call(&mut self, node: &'ast ExprMethodCall) {
        self.method |= node.method == self.name;
        visit::visit_expr_method_call(self, node);
    }

    fn visit_expr_call(&mut self, node: &'ast ExprCall) {
        if let syn::Expr::Path(path) = node.func.as_ref() {
            self.function |= path_contains(&path.path, self.name);
        }
        visit::visit_expr_call(self, node);
    }
}

#[derive(Default)]
struct IdentifierVisitor {
    identifiers: BTreeSet<String>,
}

impl<'ast> Visit<'ast> for IdentifierVisitor {
    fn visit_path(&mut self, node: &'ast Path) {
        self.identifiers.extend(
            node.segments
                .iter()
                .map(|segment| segment.ident.to_string()),
        );
        visit::visit_path(self, node);
    }
}

struct IdentifierReferenceVisitor<'a> {
    name: &'a str,
    found: bool,
}

impl<'ast> Visit<'ast> for IdentifierReferenceVisitor<'_> {
    fn visit_ident(&mut self, ident: &'ast syn::Ident) {
        self.found |= ident == self.name;
    }
}

struct AttributeVisitor<'a> {
    name: &'a str,
    found: bool,
}

impl<'ast> Visit<'ast> for AttributeVisitor<'_> {
    fn visit_attribute(&mut self, attribute: &'ast syn::Attribute) {
        self.found |= path_contains(attribute.path(), self.name);
        visit::visit_attribute(self, attribute);
    }
}

struct MacroVisitor<'a> {
    name: &'a str,
    found: bool,
}

impl<'ast> Visit<'ast> for MacroVisitor<'_> {
    fn visit_macro(&mut self, item: &'ast Macro) {
        self.found |= path_contains(&item.path, self.name);
        visit::visit_macro(self, item);
    }
}

#[cfg(test)]
mod tests {
    use super::RustFacts;

    #[test]
    fn comments_and_strings_cannot_fool_semantic_guards() {
        let facts = RustFacts::parse(
            r#"
            // struct FakeOwner { locator: SessionResources }
            const LIE: &str = "capture SessionResources forbidden_call() leptos #[component] view!";
            struct RealOwner { authority: RenderContextAuthority }
            impl RealOwner { fn act(&self) { self.capture(); } }
            "#,
        );
        assert!(!facts.has_struct("FakeOwner"));
        assert!(!facts.contains_type("SessionResources"));
        assert!(!facts.has_function_call("forbidden_call"));
        assert!(!facts.references_identifier("leptos"));
        assert!(!facts.has_attribute("component"));
        assert!(!facts.has_macro_invocation("view"));
        assert!(facts.struct_field_type_contains(
            "RealOwner",
            "authority",
            "RenderContextAuthority"
        ));
        assert!(facts.has_method_call("capture"));
    }

    #[test]
    fn formatting_does_not_change_structural_facts() {
        for source in [
            "struct Owner { value: Option<Context> } impl Owner { fn run(&self){work();} }",
            "struct Owner\n{\n value : Option < Context >,\n}\nimpl Owner {\nfn run(&self) { work ( ); }\n}",
        ] {
            let facts = RustFacts::parse(source);
            assert!(facts.struct_field_type_contains("Owner", "value", "Context"));
            assert!(facts.has_impl_method("Owner", "run"));
            assert!(facts.has_function_call("work"));
        }
    }

    #[test]
    fn imports_visibility_attributes_and_macros_are_ast_facts() {
        let facts = RustFacts::parse(
            r#"
            use crate::app::view::Panel;
            pub struct Owner { pub value: ReadSignal<u8>, private: RwSignal<u8> }
            #[component]
            fn Panel() { view! { <div/> } }
            "#,
        );
        assert!(facts.uses_path(&["crate", "app", "view"]));
        assert!(facts.public_struct_field_type_contains("Owner", "value", "ReadSignal"));
        assert!(!facts.public_struct_field_type_contains("Owner", "private", "RwSignal"));
        assert!(facts.has_attribute("component"));
        assert!(facts.has_macro_invocation("view"));
    }
}
