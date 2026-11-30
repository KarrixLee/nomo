//! JavaScript value rules for the agents' JSON as the TypeScript scanner read it: truthiness, `${value}`
//! and `?.` property reads on whatever type a field turns out to hold (`core/activity*.ts`).
//!
//! The scanner never builds a JSON tree for a line: each reader deserializes straight into a borrowed
//! struct of the few fields it needs, and these wrappers make a wrongly-typed field read the way
//! `JSON.parse` + property access read it, instead of failing the whole line.

use std::borrow::Cow;
use std::fmt;

use serde::de::{self, Deserializer, IgnoredAny, MapAccess, SeqAccess, Visitor};

use crate::base::json::{LenientNumber, js_number_text};

/// Any JSON value reduced to what the scanner looks at: its truthiness and its `${value}` text.
#[derive(Debug, Default, Clone, PartialEq)]
pub enum JsPrim<'a> {
    /// The key was not there (`undefined`).
    #[default]
    Undefined,
    Null,
    Bool(bool),
    Num(f64),
    Str(Cow<'a, str>),
    Object,
    /// An array, kept as its `join(",")` text: `${[1, "a"]}` is `1,a`.
    Array(String),
}

impl JsPrim<'_> {
    /// JavaScript truthiness.
    pub fn truthy(&self) -> bool {
        match self {
            JsPrim::Undefined | JsPrim::Null => false,
            JsPrim::Bool(b) => *b,
            JsPrim::Num(n) => *n != 0.0 && !n.is_nan(),
            JsPrim::Str(s) => !s.is_empty(),
            JsPrim::Object | JsPrim::Array(_) => true,
        }
    }

    /// `x == null`.
    pub fn is_nullish(&self) -> bool {
        matches!(self, JsPrim::Undefined | JsPrim::Null)
    }

    /// `String(x)`, as a template literal prints it.
    pub fn template(&self) -> Cow<'_, str> {
        match self {
            JsPrim::Undefined => Cow::Borrowed("undefined"),
            JsPrim::Null => Cow::Borrowed("null"),
            JsPrim::Bool(true) => Cow::Borrowed("true"),
            JsPrim::Bool(false) => Cow::Borrowed("false"),
            JsPrim::Num(n) => Cow::Owned(js_number_text(*n)),
            JsPrim::Str(s) => Cow::Borrowed(s),
            JsPrim::Object => Cow::Borrowed("[object Object]"),
            JsPrim::Array(joined) => Cow::Borrowed(joined),
        }
    }

    /// The scanner's `num()`: a finite number above 0, else 0.
    pub fn num(&self) -> f64 {
        match self {
            JsPrim::Num(n) if n.is_finite() && *n > 0.0 => *n,
            _ => 0.0,
        }
    }

    /// `typeof x === "string" ? x : undefined`.
    pub fn as_str(&self) -> Option<&str> {
        match self {
            JsPrim::Str(s) => Some(s),
            _ => None,
        }
    }

    /// `typeof x === "number"`.
    pub fn as_num(&self) -> Option<f64> {
        match self {
            JsPrim::Num(n) => Some(*n),
            _ => None,
        }
    }
}

impl<'de: 'a, 'a> de::Deserialize<'de> for JsPrim<'a> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserializer.deserialize_any(PrimVisitor(std::marker::PhantomData))
    }
}

struct PrimVisitor<'a>(std::marker::PhantomData<&'a ()>);

impl<'de: 'a, 'a> Visitor<'de> for PrimVisitor<'a> {
    type Value = JsPrim<'a>;
    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("any JSON value")
    }
    fn visit_bool<E: de::Error>(self, v: bool) -> Result<Self::Value, E> {
        Ok(JsPrim::Bool(v))
    }
    #[expect(
        clippy::cast_precision_loss,
        reason = "deliberate: a JSON integer is a JavaScript number (an f64), rounded the same way"
    )]
    fn visit_i64<E: de::Error>(self, v: i64) -> Result<Self::Value, E> {
        Ok(JsPrim::Num(v as f64))
    }
    #[expect(
        clippy::cast_precision_loss,
        reason = "deliberate: a JSON integer is a JavaScript number (an f64), rounded the same way"
    )]
    fn visit_u64<E: de::Error>(self, v: u64) -> Result<Self::Value, E> {
        Ok(JsPrim::Num(v as f64))
    }
    fn visit_f64<E: de::Error>(self, v: f64) -> Result<Self::Value, E> {
        Ok(JsPrim::Num(v))
    }
    fn visit_borrowed_str<E: de::Error>(self, v: &'de str) -> Result<Self::Value, E> {
        Ok(JsPrim::Str(Cow::Borrowed(v)))
    }
    fn visit_str<E: de::Error>(self, v: &str) -> Result<Self::Value, E> {
        Ok(JsPrim::Str(Cow::Owned(v.to_owned())))
    }
    fn visit_string<E: de::Error>(self, v: String) -> Result<Self::Value, E> {
        Ok(JsPrim::Str(Cow::Owned(v)))
    }
    fn visit_unit<E: de::Error>(self) -> Result<Self::Value, E> {
        Ok(JsPrim::Null)
    }
    fn visit_none<E: de::Error>(self) -> Result<Self::Value, E> {
        Ok(JsPrim::Null)
    }
    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
        while map.next_entry::<IgnoredAny, IgnoredAny>()?.is_some() {}
        Ok(JsPrim::Object)
    }
    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
        // Array.prototype.join: null and undefined elements print as empty.
        let mut joined = String::new();
        let mut first = true;
        while let Some(item) = seq.next_element::<JsPrim<'_>>()? {
            if !first {
                joined.push(',');
            }
            first = false;
            if !item.is_nullish() {
                joined.push_str(&item.template());
            }
        }
        Ok(JsPrim::Array(joined))
    }
}

/// `a === b` on two JavaScript numbers: exact, as TypeScript compared them (never with a margin); these
/// are counts, offsets and protobuf numbers.
pub fn js_eq(a: f64, b: f64) -> bool {
    a == b
}

/// The scanner's `num()` of a field read as `typeof x === "number"`: a finite number above 0, else 0.
pub fn num(n: LenientNumber) -> f64 {
    n.0.filter(|n| n.is_finite() && *n > 0.0).unwrap_or(0.0)
}

/// A field whose PROPERTIES are read (`x?.y`): an object is parsed into `T`; an array is an object with
/// no such properties (`T::default()`); any other value has none either (`None`). `truthy` is the value's
/// own truthiness, for the `if (!x)` checks in front of the reads.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct JsObj<T> {
    pub obj: Option<T>,
    pub truthy: bool,
}

impl<T> JsObj<T> {
    /// The parsed object (or array), if the value had properties at all.
    pub fn get(&self) -> Option<&T> {
        self.obj.as_ref()
    }
}

impl<'de, T: de::Deserialize<'de> + Default> de::Deserialize<'de> for JsObj<T> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct ObjVisitor<T>(std::marker::PhantomData<T>);
        impl<'de, T: de::Deserialize<'de> + Default> Visitor<'de> for ObjVisitor<T> {
            type Value = JsObj<T>;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("any JSON value")
            }
            fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<Self::Value, A::Error> {
                let obj = T::deserialize(de::value::MapAccessDeserializer::new(map))?;
                Ok(JsObj {
                    obj: Some(obj),
                    truthy: true,
                })
            }
            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
                while seq.next_element::<IgnoredAny>()?.is_some() {}
                Ok(JsObj {
                    obj: Some(T::default()),
                    truthy: true,
                })
            }
            fn visit_bool<E: de::Error>(self, v: bool) -> Result<Self::Value, E> {
                Ok(prim(v))
            }
            fn visit_i64<E: de::Error>(self, v: i64) -> Result<Self::Value, E> {
                Ok(prim(v != 0))
            }
            fn visit_u64<E: de::Error>(self, v: u64) -> Result<Self::Value, E> {
                Ok(prim(v != 0))
            }
            fn visit_f64<E: de::Error>(self, v: f64) -> Result<Self::Value, E> {
                Ok(prim(v != 0.0 && !v.is_nan()))
            }
            fn visit_str<E: de::Error>(self, v: &str) -> Result<Self::Value, E> {
                Ok(prim(!v.is_empty()))
            }
            fn visit_unit<E: de::Error>(self) -> Result<Self::Value, E> {
                Ok(prim(false))
            }
            fn visit_none<E: de::Error>(self) -> Result<Self::Value, E> {
                Ok(prim(false))
            }
        }
        fn prim<T>(truthy: bool) -> JsObj<T> {
            JsObj { obj: None, truthy }
        }
        deserializer.deserialize_any(ObjVisitor(std::marker::PhantomData))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(serde::Deserialize, Default, Debug, PartialEq)]
    struct Inner<'a> {
        #[serde(borrow, default)]
        x: JsPrim<'a>,
    }

    #[test]
    fn prims_print_and_test_like_javascript() {
        fn p(t: &str) -> JsPrim<'_> {
            serde_json::from_str(t).unwrap()
        }
        assert_eq!(
            p("[1,null,\"a\",[2,3],{}]").template(),
            "1,,a,2,3,[object Object]"
        );
        assert_eq!(p("1e21").template(), "1e+21");
        assert_eq!(p("null").template(), "null");
        assert!(!p("0").truthy() && !p("\"\"").truthy() && p("[]").truthy() && p("{}").truthy());
        assert_eq!(JsPrim::Undefined.template(), "undefined");
        assert_eq!(p("-3").num(), 0.0);
        assert_eq!(p("2.5").num(), 2.5);
        assert_eq!(p("\"5\"").num(), 0.0);
    }

    #[test]
    fn objects_arrays_and_primitives_have_properties_or_not() {
        fn o(t: &str) -> JsObj<Inner<'_>> {
            serde_json::from_str(t).unwrap()
        }
        assert_eq!(o("{\"x\":5}").get().unwrap().x, JsPrim::Num(5.0));
        assert_eq!(o("[1]").get().unwrap().x, JsPrim::Undefined);
        let s = o("\"str\"");
        assert!(s.get().is_none() && s.truthy);
        assert!(!o("0").truthy && !o("null").truthy);
    }
}
