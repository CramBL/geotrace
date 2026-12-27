use std::collections::BTreeMap;

use hdf5_pure::{AttrValue, Attribute, Dataset, Datatype, Error, FormatError, Group};

pub(crate) struct DecodedAttrs {
    pub(crate) values: BTreeMap<String, AttrValue>,
    pub(crate) names: Vec<String>,
}

/// The attribute reads that [`Group`] and [`Dataset`] both have.
pub(crate) trait AttributeOwner {
    fn attrs(&self) -> Result<BTreeMap<String, AttrValue>, Error>;

    fn attr_datatypes(&self) -> Result<BTreeMap<String, Datatype>, Error>;

    fn attr(&self, name: &str) -> Result<Option<Attribute>, Error>;

    /// The attributes whose value decodes. [`Self::attrs`] fails on the first damaged value.
    fn decodable_attrs(&self) -> Result<BTreeMap<String, AttrValue>, Error> {
        match self.attrs() {
            Err(Error::AttributeDecode { .. }) => Ok(self.decode_attrs_individually()?.values),
            attrs => attrs,
        }
    }

    /// Returns decoded attributes and every stored attribute name.
    ///
    /// Calls [`Self::attr_datatypes`] even when [`Self::attrs`] succeeds:
    /// [`Self::attrs`] omits attributes with unsupported datatypes without
    /// failing.
    fn decodable_attrs_with_names(&self) -> Result<DecodedAttrs, Error> {
        match self.attrs() {
            Ok(values) => {
                let names = self.attr_datatypes()?.into_keys().collect();
                Ok(DecodedAttrs { values, names })
            }
            Err(Error::AttributeDecode { .. }) => self.decode_attrs_individually(),
            Err(error) => Err(error),
        }
    }

    fn decode_attrs_individually(&self) -> Result<DecodedAttrs, Error> {
        let names: Vec<String> = self.attr_datatypes()?.into_keys().collect();
        let mut values = BTreeMap::new();
        for name in &names {
            let Some(attribute) = self.attr(name)? else {
                continue;
            };
            match attribute.value() {
                Ok(value) => {
                    values.insert(name.clone(), value);
                }
                Err(
                    error @ Error::AttributeDecode {
                        source: FormatError::Source(_),
                        ..
                    },
                ) => return Err(error),
                Err(Error::AttributeDatatypeUnsupported { .. }) => {}
                Err(error) => log::error!("Skipping an undecodable attribute: {error:#}"),
            }
        }
        Ok(DecodedAttrs { values, names })
    }
}

impl AttributeOwner for Dataset {
    fn attrs(&self) -> Result<BTreeMap<String, AttrValue>, Error> {
        self.attrs()
    }

    fn attr_datatypes(&self) -> Result<BTreeMap<String, Datatype>, Error> {
        self.attr_datatypes()
    }

    fn attr(&self, name: &str) -> Result<Option<Attribute>, Error> {
        self.attr(name)
    }
}

impl AttributeOwner for Group {
    fn attrs(&self) -> Result<BTreeMap<String, AttrValue>, Error> {
        self.attrs()
    }

    fn attr_datatypes(&self) -> Result<BTreeMap<String, Datatype>, Error> {
        self.attr_datatypes()
    }

    fn attr(&self, name: &str) -> Result<Option<Attribute>, Error> {
        self.attr(name)
    }
}
