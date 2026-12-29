use crate::Error;

/// Reserves a fixed buffer and reports missing memory instead of aborting.
pub(crate) fn buffer<T: Clone + Default>(len: usize) -> Result<Box<[T]>, Error> {
    let mut items = list(len)?;
    items.resize(len, T::default());
    Ok(items.into_boxed_slice())
}

/// An empty list with room for exactly `len` items.
pub(crate) fn list<T>(len: usize) -> Result<Vec<T>, Error> {
    let mut items = Vec::new();
    items
        .try_reserve_exact(len)
        .map_err(|_| Error::OutOfMemory)?;
    Ok(items)
}
