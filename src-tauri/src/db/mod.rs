mod assets;
mod catalog;
mod counts;
mod filters;
mod folders;
mod open;
mod search;

pub use assets::*;
pub use catalog::*;
pub use counts::*;
pub use filters::*;
pub use folders::*;
pub use open::*;
pub(crate) use search::{SearchMode, SearchRule, SearchScope, matching_search_ids, register_search_functions, search_number};
pub use search::{
    SavedSearch, SearchCriteria, SearchExifValues, delete_saved_search, list_saved_searches, save_search,
    search_exif_values,
};

#[cfg(test)]
#[path = "tests/search.rs"]
mod search_tests;

// Register test suites here to preserve their original harness paths.
#[cfg(test)]
#[path = "tests/open.rs"]
mod catalog_open_tests;

#[cfg(test)]
#[path = "tests/folders.rs"]
mod folder_path_tests;

#[cfg(test)]
include!("tests/assets.rs");

#[cfg(test)]
#[path = "tests/benches.rs"]
mod benches;
