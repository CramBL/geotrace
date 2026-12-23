use std::collections::BTreeMap;

use hdf5_pure::{AttrValue, Attribute, Dataset, Datatype, Error, FormatError, Group};

/// The attribute reads that [`Group`] and [`Dataset`] both have.
pub(crate) trait AttributeOwner {
    fn attrs(&self) -> Result<BTreeMap<String, AttrValue>, Error>;

    fn attr_datatypes(&self) -> Result<BTreeMap<String, Datatype>, Error>;

    fn attr(&self, name: &str) -> Result<Option<Attribute>, Error>;

    /// The attributes whose value decodes. [`Self::attrs`] fails on the first damaged value.
    fn decodable_attrs(&self) -> Result<BTreeMap<String, AttrValue>, Error> {
        match self.attrs() {
            Err(Error::AttributeDecode { .. }) => {}
            attrs => return attrs,
        }
        let mut attrs = BTreeMap::new();
        for name in self.attr_datatypes()?.into_keys() {
            let Some(attribute) = self.attr(&name)? else {
                continue;
            };
            match attribute.value() {
                Ok(value) => {
                    attrs.insert(name, value);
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
        Ok(attrs)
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
