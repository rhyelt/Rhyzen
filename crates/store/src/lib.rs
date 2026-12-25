//! Persistent browser data in a redb database: history, bookmarks and
//! `localStorage`.

use redb::{Database, ReadableDatabase, ReadableTable, TableDefinition};
use std::collections::BTreeMap;
use std::path::Path;

/// Milliseconds since the epoch -> (url, title).
const HISTORY: TableDefinition<u64, (&str, &str)> = TableDefinition::new("history");
/// url -> title.
const BOOKMARKS: TableDefinition<&str, &str> = TableDefinition::new("bookmarks");
/// (origin, key) -> value.
const STORAGE: TableDefinition<(&str, &str), &str> = TableDefinition::new("local_storage");

const HISTORY_LIMIT: u64 = 10_000;

pub type Error = redb::Error;

pub struct Store(Database);

impl Store {
    pub fn open(path: &Path) -> Result<Store, Error> {
        let mut options = std::fs::OpenOptions::new();
        options.read(true).write(true).create(true).truncate(false);
        // Browsing data is private to the user.
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        options.open(path).map_err(redb::StorageError::Io)?;
        let db = Database::create(path)?;
        let tx = db.begin_write()?;
        tx.open_table(HISTORY)?;
        tx.open_table(BOOKMARKS)?;
        tx.open_table(STORAGE)?;
        tx.commit()?;
        Ok(Store(db))
    }

    pub fn add_history(&self, millis: u64, url: &str, title: &str) -> Result<(), Error> {
        let tx = self.0.begin_write()?;
        {
            let mut t = tx.open_table(HISTORY)?;
            t.insert(millis, (url, title))?;
            while redb::ReadableTableMetadata::len(&t)? > HISTORY_LIMIT {
                t.pop_first()?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    /// Newest first: (url, title).
    pub fn history(&self, limit: usize) -> Result<Vec<(String, String)>, Error> {
        let tx = self.0.begin_read()?;
        let t = tx.open_table(HISTORY)?;
        t.iter()?
            .rev()
            .take(limit)
            .map(|r| {
                let (_, v) = r?;
                let (url, title) = v.value();
                Ok((url.to_owned(), title.to_owned()))
            })
            .collect()
    }

    pub fn clear_history(&self) -> Result<(), Error> {
        let tx = self.0.begin_write()?;
        tx.open_table(HISTORY)?.retain(|_, _| false)?;
        tx.commit()?;
        Ok(())
    }

    /// Returns whether the URL is bookmarked afterwards.
    pub fn toggle_bookmark(&self, url: &str, title: &str) -> Result<bool, Error> {
        let tx = self.0.begin_write()?;
        let added;
        {
            let mut t = tx.open_table(BOOKMARKS)?;
            added = t.remove(url)?.is_none();
            if added {
                t.insert(url, title)?;
            }
        }
        tx.commit()?;
        Ok(added)
    }

    /// (url, title), ordered by URL.
    pub fn bookmarks(&self) -> Result<Vec<(String, String)>, Error> {
        let tx = self.0.begin_read()?;
        let t = tx.open_table(BOOKMARKS)?;
        t.iter()?
            .map(|r| {
                let (k, v) = r?;
                Ok((k.value().to_owned(), v.value().to_owned()))
            })
            .collect()
    }

    pub fn load_storage(&self, origin: &str) -> Result<BTreeMap<String, String>, Error> {
        let tx = self.0.begin_read()?;
        let t = tx.open_table(STORAGE)?;
        let mut out = BTreeMap::new();
        for entry in t.range((origin, "")..)? {
            let (k, v) = entry?;
            let (o, key) = k.value();
            if o != origin {
                break;
            }
            out.insert(key.to_owned(), v.value().to_owned());
        }
        Ok(out)
    }

    pub fn save_storage(&self, origin: &str, data: &BTreeMap<String, String>) -> Result<(), Error> {
        let tx = self.0.begin_write()?;
        {
            let mut t = tx.open_table(STORAGE)?;
            t.retain(|(o, _), _| o != origin)?;
            for (k, v) in data {
                t.insert((origin, k.as_str()), v.as_str())?;
            }
        }
        tx.commit()?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn persists_across_reopen() {
        let path = std::env::temp_dir().join(format!("rz-store-{}.redb", std::process::id()));
        {
            let s = Store::open(&path).unwrap();
            s.add_history(1, "https://a/", "A").unwrap();
            s.add_history(2, "https://b/", "B").unwrap();
            assert!(s.toggle_bookmark("https://a/", "A").unwrap());
            s.save_storage("https://a", &BTreeMap::from([("k".into(), "v".into())])).unwrap();
            s.save_storage("https://ab", &BTreeMap::from([("z".into(), "1".into())])).unwrap();
        }
        let s = Store::open(&path).unwrap();
        assert_eq!(s.history(10).unwrap()[0].0, "https://b/");
        assert_eq!(s.bookmarks().unwrap().len(), 1);
        assert!(!s.toggle_bookmark("https://a/", "A").unwrap());
        assert_eq!(s.load_storage("https://a").unwrap().len(), 1);
        std::fs::remove_file(path).unwrap();
    }
}
