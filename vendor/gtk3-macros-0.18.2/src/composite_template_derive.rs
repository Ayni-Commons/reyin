// Take a look at the license at the top of the repository in the LICENSE file.

use proc_macro2::TokenStream;

use quote::quote;
use syn::Data;

use std::string::ToString;

use crate::attribute_parser::*;
use crate::util::*;

fn gen_set_template(source: TemplateSource) -> TokenStream {
    match source {
        TemplateSource::File(file) => quote! {
            let t = include_bytes!(#file);
            klass.set_template(t);
        },
        TemplateSource::Resource(resource) => quote! {
            klass.set_template_from_resource(&#resource);
        },
        TemplateSource::String(template) => quote! {
            klass.set_template(&#template);
        },
    }
}

fn gen_template_child_bindings(fields: &syn::Fields) -> syn::Result<TokenStream> {
    let attributed_fields = parse_fields(fields)?;
    let crate_ident = crate_ident_new();

    let recurse = attributed_fields.iter().map(|field| match field.attr.ty {
        FieldAttributeType::TemplateChild => {
            let mut value_id = &field.ident.to_string();
            let ident = &field.ident;
            field.attr.args.iter().for_each(|arg| match arg {
                FieldAttributeArg::Id(value) => {
                    value_id = value;
                }
            });

            quote! {
                klass.bind_template_child_with_offset(
                    &#value_id,
                    #crate_ident::offset_of!(Self => #ident),
                );
            }
        }
    });

    Ok(quote! { #(#recurse)* })
}

pub fn impl_composite_template(input: &syn::DeriveInput) -> TokenStream {
    let name = &input.ident;

    let source = match parse_template_source(input) {
        Ok(v) => v,
        Err(e) => return syn::Error::new(proc_macro2::Span::call_site(), format!("{}: derive(CompositeTemplate) requires #[template(...)] to specify 'file', 'resource', or 'string'", e)).into_compile_error(),
    };

    let set_template = gen_set_template(source);

    let fields = match input.data {
        Data::Struct(ref s) => &s.fields,
        _ => {
            return syn::Error::new_spanned(
                input,
                "derive(CompositeTemplate) only supports structs",
            )
            .into_compile_error()
        }
    };

    let template_children = match gen_template_child_bindings(fields) {
        Ok(tokens) => tokens,
        Err(error) => return error.into_compile_error(),
    };

    let crate_ident = crate_ident_new();
    quote! {
        impl #crate_ident::subclass::widget::CompositeTemplate for #name {
            fn bind_template(klass: &mut Self::Class) {
                #set_template

                unsafe {
                    #template_children
                }
            }
        }
    }
}

#[cfg(test)]
mod diagnostic_tests {
    use super::*;
    #[test]
    fn invalid_template_targets_and_children_return_compile_errors() {
        let missing: syn::DeriveInput = syn::parse_quote!(
            struct Example {}
        );
        assert!(impl_composite_template(&missing)
            .to_string()
            .contains("compile_error"));
        let wrong: syn::DeriveInput = syn::parse_quote!(
            #[template(string = "<interface/>")]
            enum Example {
                Value,
            }
        );
        assert!(impl_composite_template(&wrong)
            .to_string()
            .contains("only supports structs"));
        let fields: syn::FieldsNamed =
            syn::parse_quote!({ #[template_child(unknown = "bad")] child: String });
        assert!(gen_template_child_bindings(&syn::Fields::Named(fields)).is_err());
    }
}
