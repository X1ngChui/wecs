//! Derive macros for WECS mod data types.
//!
//! ```ignore
//! // Hot-path POD component (zero-copy): must be #[repr(C)], no padding.
//! #[derive(Component, Clone, Copy)]
//! #[component(pod)]
//! struct Health { current: f32, max: f32 }
//!
//! // Rich component (default): serialized with serde/postcard — Vec, String,
//! // HashMap and friends all work.
//! #[derive(Component, Clone, Serialize, Deserialize)]
//! struct Inventory { items: Vec<String> }
//!
//! // Mirror of a component defined by another mod (or the engine).
//! #[derive(Component, Clone, Copy)]
//! #[component(pod, import = "engine::Transform2D")]
//! struct Transform2D { x: f32, y: f32, rot: f32, scale: f32 }
//!
//! // Events are POD, same attribute grammar.
//! #[derive(Event, Clone, Copy)]
//! #[event(pod)]
//! struct Death { entity: u64 }
//! ```
//!
//! Attributes: `pod` (zero-copy layout), `name = "X"` (override the registered
//! name; defaults to the type name), `import = "mod::X"` (reference another
//! mod's definition instead of defining one), `soft` (with `import`: resolve
//! optionally via `try_component`).

use proc_macro::TokenStream;
use quote::quote;
use syn::{parse_macro_input, Data, DeriveInput, Fields};

struct Opts {
    pod: bool,
    name: Option<String>,
    import: Option<String>,
}

fn parse_opts(input: &DeriveInput, attr_name: &str) -> Result<Opts, syn::Error> {
    let mut opts = Opts { pod: false, name: None, import: None };
    for attr in &input.attrs {
        if !attr.path().is_ident(attr_name) {
            continue;
        }
        attr.parse_nested_meta(|meta| {
            if meta.path.is_ident("pod") {
                opts.pod = true;
                Ok(())
            } else if meta.path.is_ident("name") {
                opts.name = Some(meta.value()?.parse::<syn::LitStr>()?.value());
                Ok(())
            } else if meta.path.is_ident("import") {
                opts.import = Some(meta.value()?.parse::<syn::LitStr>()?.value());
                Ok(())
            } else {
                Err(meta.error("expected `pod`, `name = \"..\"` or `import = \"..\"`"))
            }
        })?;
    }
    Ok(opts)
}

fn has_repr_c(input: &DeriveInput) -> bool {
    input.attrs.iter().any(|attr| {
        if !attr.path().is_ident("repr") {
            return false;
        }
        let mut found = false;
        let _ = attr.parse_nested_meta(|meta| {
            if meta.path.is_ident("C") {
                found = true;
            }
            Ok(())
        });
        found
    })
}

/// Generated for `pod` types: assert `#[repr(C)]`, every field is Pod, and the
/// struct has no padding — then the unsafe bytemuck impls are sound.
fn pod_safety(input: &DeriveInput) -> Result<proc_macro2::TokenStream, syn::Error> {
    if !has_repr_c(input) {
        return Err(syn::Error::new_spanned(
            &input.ident,
            "pod components must be #[repr(C)]",
        ));
    }
    let Data::Struct(data) = &input.data else {
        return Err(syn::Error::new_spanned(
            &input.ident,
            "pod components must be structs",
        ));
    };
    let field_types: Vec<_> = match &data.fields {
        Fields::Named(f) => f.named.iter().map(|f| f.ty.clone()).collect(),
        Fields::Unnamed(f) => f.unnamed.iter().map(|f| f.ty.clone()).collect(),
        Fields::Unit => vec![],
    };
    let ident = &input.ident;
    Ok(quote! {
        const _: () = {
            // Every field must itself be Pod...
            fn __assert_field_pod<T: ::wecs_guest::__private::bytemuck::Pod>() {}
            fn __assert_all_fields() { #( __assert_field_pod::<#field_types>(); )* }
            // ...and the struct must have no padding bytes.
            const __FIELDS_SIZE: usize = 0 #( + ::core::mem::size_of::<#field_types>() )*;
            assert!(
                ::core::mem::size_of::<#ident>() == __FIELDS_SIZE,
                "pod type has padding; reorder fields or add explicit `_pad` fields"
            );
        };
        // SAFETY: repr(C), all fields Pod, no padding — asserted above.
        unsafe impl ::wecs_guest::__private::bytemuck::Zeroable for #ident {}
        unsafe impl ::wecs_guest::__private::bytemuck::Pod for #ident {}
    })
}

#[proc_macro_derive(Component, attributes(component))]
pub fn derive_component(input: TokenStream) -> TokenStream {
    let input = parse_macro_input!(input as DeriveInput);
    let opts = match parse_opts(&input, "component") {
        Ok(o) => o,
        Err(e) => return e.to_compile_error().into(),
    };
    let ident = &input.ident;
    let name = match (&opts.import, &opts.name) {
        (Some(path), _) => path.clone(),
        (None, Some(name)) => name.clone(),
        (None, None) => ident.to_string(),
    };
    let imported = opts.import.is_some();

    let (pod_impls, pod_size, encode, decode) = if opts.pod {
        let safety = match pod_safety(&input) {
            Ok(t) => t,
            Err(e) => return e.to_compile_error().into(),
        };
        (
            safety,
            quote! { Some(::core::mem::size_of::<#ident>() as u32) },
            quote! { out.extend_from_slice(::wecs_guest::__private::bytemuck::bytes_of(self)); },
            quote! { ::wecs_guest::__private::bytemuck::pod_read_unaligned(bytes) },
        )
    } else {
        (
            quote! {},
            quote! { None },
            quote! { ::wecs_guest::__private::encode_serde(self, out); },
            quote! { ::wecs_guest::__private::decode_serde(bytes) },
        )
    };

    quote! {
        #pod_impls
        impl ::wecs_guest::ComponentData for #ident {
            const NAME: &'static str = #name;
            const IMPORTED: bool = #imported;
            const POD_SIZE: ::core::option::Option<u32> = #pod_size;
            fn encode(&self, out: &mut ::std::vec::Vec<u8>) { #encode }
            fn decode(bytes: &[u8]) -> Self { #decode }
        }
    }
    .into()
}

#[proc_macro_derive(Event, attributes(event))]
pub fn derive_event(input: TokenStream) -> TokenStream {
    let input = parse_macro_input!(input as DeriveInput);
    let opts = match parse_opts(&input, "event") {
        Ok(o) => o,
        Err(e) => return e.to_compile_error().into(),
    };
    let ident = &input.ident;
    let name = match (&opts.import, &opts.name) {
        (Some(path), _) => path.clone(),
        (None, Some(name)) => name.clone(),
        (None, None) => ident.to_string(),
    };
    let imported = opts.import.is_some();

    // Events ride fixed-size queues: always pod.
    let safety = match pod_safety(&input) {
        Ok(t) => t,
        Err(e) => return e.to_compile_error().into(),
    };

    quote! {
        #safety
        impl ::wecs_guest::EventData for #ident {
            const NAME: &'static str = #name;
            const IMPORTED: bool = #imported;
            fn encode(&self, out: &mut ::std::vec::Vec<u8>) {
                out.extend_from_slice(::wecs_guest::__private::bytemuck::bytes_of(self));
            }
            fn decode(bytes: &[u8]) -> Self {
                ::wecs_guest::__private::bytemuck::pod_read_unaligned(bytes)
            }
        }
    }
    .into()
}
