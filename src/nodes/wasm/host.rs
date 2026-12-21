//! What a tool can reach on the host: WASI input/output that leads nowhere,
//! and read-only files that look the same on every machine. Every other
//! import is denied.

use std::collections::{HashMap, VecDeque};

use thiserror::Error;
use wasmtime::component::types::ComponentItem;
use wasmtime::component::{
    Component, HasData, Linker, LinkerInstance, Resource, ResourceTable, ResourceType,
};
use wasmtime::{Engine, ResourceLimiter};
use wasmtime_wasi::cli::{WasiCli, WasiCliView};
use wasmtime_wasi::filesystem::{WasiFilesystem, WasiFilesystemCtxView, WasiFilesystemView};
use wasmtime_wasi::p2::bindings::sync::filesystem::types::{
    self, Advice, Descriptor, DescriptorFlags, DescriptorStat, DescriptorType, DirectoryEntry,
    DirectoryEntryStream, ErrorCode, Filesize, HostDescriptor, HostDirectoryEntryStream,
    MetadataHashValue, NewTimestamp, OpenFlags, PathFlags,
};
use wasmtime_wasi::p2::bindings::{cli, filesystem, sync};
use wasmtime_wasi::p2::{DynInputStream, DynOutputStream, DynPollable, FsError, FsResult, IoError};
use wasmtime_wasi::{FsPerms, WasiCtx, WasiCtxView, WasiView};

use crate::config::LoadedFolder;

/// Why the host stopped a call, carried inside the error wasmtime returns.
#[derive(Debug, Error)]
pub(super) enum Stop {
    /// The call's memories and tables would exceed its limit.
    #[error("memory limit exceeded")]
    Memory,
    /// The call's time ran out, or nobody waits for its result any more.
    #[error("time limit exceeded")]
    Time,
    /// The tool called a function that no setting grants.
    #[error("access denied: {0}")]
    Denied(String),
}

/// How many files, folders and listings a call may have open at once. A fixed
/// number, because the limit of the process differs between machines.
const MAX_OPEN: usize = 256;

/// The state of one tool call.
pub(super) struct Host {
    ctx: WasiCtx,
    table: ResourceTable,
    memory: MemoryLimit,
    /// The number given to each file, by its real metadata hash.
    identities: HashMap<(u64, u64), u64>,
    /// The entries not yet read of each open directory listing.
    listings: HashMap<u32, VecDeque<DirectoryEntry>>,
}

impl Host {
    /// The state of a call that may read `folders` and use `memory_mib` MiB.
    pub(super) fn new(folders: &[LoadedFolder], memory_mib: u32) -> wasmtime::Result<Self> {
        // By default there are no arguments, environment or folders, stdin is
        // closed and output is discarded.
        let mut ctx = WasiCtx::builder();
        // A call has a thread of its own, so its file access needs no other.
        ctx.allow_blocking_current_thread(true);
        for folder in folders {
            ctx.preopened_dir(&folder.host, &folder.path, FsPerms::ReadOnly)?;
        }
        // A full table stops the call, so the tool never sees an error whose
        // timing it could turn into a result.
        let mut table = ResourceTable::new();
        table.set_max_capacity(MAX_OPEN + folders.len());
        Ok(Self {
            ctx: ctx.build(),
            table,
            memory: MemoryLimit {
                used: 0,
                limit: u64::from(memory_mib) << 20,
            },
            identities: HashMap::new(),
            listings: HashMap::new(),
        })
    }

    /// The limiter of the call's memories and tables.
    pub(super) fn memory(&mut self) -> &mut dyn ResourceLimiter {
        &mut self.memory
    }

    fn files(&mut self) -> FilesView<'_> {
        FilesView {
            wasi: WasiFilesystemCtxView {
                ctx: self.ctx.filesystem(),
                table: &mut self.table,
            },
            identities: &mut self.identities,
            listings: &mut self.listings,
        }
    }
}

impl WasiView for Host {
    fn ctx(&mut self) -> WasiCtxView<'_> {
        WasiCtxView {
            ctx: &mut self.ctx,
            table: &mut self.table,
        }
    }
}

/// Bounds the sum of a call's memories and tables, and stops the call at the
/// bound instead of letting `memory.grow` fail.
struct MemoryLimit {
    used: u64,
    limit: u64,
}

impl MemoryLimit {
    /// Bytes counted for one table element.
    const ELEMENT: u64 = 8;

    /// Counts a growth from `current` to `desired` units of `unit` bytes.
    /// `Ok(false)` refuses one past the module's own `maximum`, as every
    /// machine would.
    fn grow(
        &mut self,
        current: usize,
        desired: usize,
        maximum: Option<usize>,
        unit: u64,
    ) -> wasmtime::Result<bool> {
        if maximum.is_some_and(|maximum| desired > maximum) {
            return Ok(false);
        }
        let added = (desired.saturating_sub(current) as u64).saturating_mul(unit);
        let used = self.used.saturating_add(added);
        if used > self.limit {
            return Err(Stop::Memory.into());
        }
        self.used = used;
        Ok(true)
    }
}

impl ResourceLimiter for MemoryLimit {
    fn memory_growing(
        &mut self,
        current: usize,
        desired: usize,
        maximum: Option<usize>,
    ) -> wasmtime::Result<bool> {
        self.grow(current, desired, maximum, 1)
    }

    /// A growth within the limit only fails for lack of memory on this
    /// machine, so the call must not go on with that answer.
    fn memory_grow_failed(&mut self, error: wasmtime::Error) -> wasmtime::Result<()> {
        Err(error)
    }

    fn table_growing(
        &mut self,
        current: usize,
        desired: usize,
        maximum: Option<usize>,
    ) -> wasmtime::Result<bool> {
        self.grow(current, desired, maximum, Self::ELEMENT)
    }

    fn table_grow_failed(&mut self, error: wasmtime::Error) -> wasmtime::Result<()> {
        Err(error)
    }
}

/// The packages whose functions are linked. A tool can import any other
/// `wasi:` interface, but a call to one of its functions stops the tool.
const LINKED: [&str; 3] = ["wasi:io/", "wasi:cli/", "wasi:filesystem/"];

/// Returns a linker with everything `component` may import.
///
/// # Errors
///
/// Returns an error if the component imports anything outside `wasi:`.
pub(super) fn linker(engine: &Engine, component: &Component) -> wasmtime::Result<Linker<Host>> {
    let mut linker = Linker::new(engine);
    let l = &mut linker;
    wasmtime_wasi_io::bindings::wasi::io::error::add_to_linker::<Host, Table>(l, |h| &mut h.table)?;
    sync::io::poll::add_to_linker::<Host, Table>(l, |h| &mut h.table)?;
    sync::io::streams::add_to_linker::<Host, Table>(l, |h| &mut h.table)?;
    cli::exit::add_to_linker::<Host, WasiCli>(l, Host::cli)?;
    cli::environment::add_to_linker::<Host, WasiCli>(l, Host::cli)?;
    cli::stdin::add_to_linker::<Host, WasiCli>(l, Host::cli)?;
    cli::stdout::add_to_linker::<Host, WasiCli>(l, Host::cli)?;
    cli::stderr::add_to_linker::<Host, WasiCli>(l, Host::cli)?;
    cli::terminal_input::add_to_linker::<Host, WasiCli>(l, Host::cli)?;
    cli::terminal_output::add_to_linker::<Host, WasiCli>(l, Host::cli)?;
    cli::terminal_stdin::add_to_linker::<Host, WasiCli>(l, Host::cli)?;
    cli::terminal_stdout::add_to_linker::<Host, WasiCli>(l, Host::cli)?;
    cli::terminal_stderr::add_to_linker::<Host, WasiCli>(l, Host::cli)?;
    filesystem::preopens::add_to_linker::<Host, WasiFilesystem>(l, Host::filesystem)?;
    types::add_to_linker::<Host, Files>(l, Host::files)?;

    for (name, import) in component.component_type().imports(engine) {
        if LINKED.iter().any(|package| name.starts_with(package)) {
            continue;
        }
        match import.ty {
            ComponentItem::ComponentInstance(interface) if name.starts_with("wasi:") => {
                let mut instance = linker.instance(name)?;
                for (item, export) in interface.exports(engine) {
                    deny(&mut instance, name, item, &export.ty)?;
                }
            }
            _ => wasmtime::bail!("it imports `{name}`, which tools may not use"),
        }
    }
    Ok(linker)
}

/// Defines `item` of the interface `interface` so that a component importing
/// it can start, but a call stops the tool.
fn deny(
    instance: &mut LinkerInstance<'_, Host>,
    interface: &str,
    item: &str,
    ty: &ComponentItem,
) -> wasmtime::Result<()> {
    match ty {
        ComponentItem::ComponentFunc(_) => {
            let function = format!("{interface}#{item}");
            instance.func_new(item, move |_, _, _, _| {
                Err(Stop::Denied(function.clone()).into())
            })
        }
        ComponentItem::Resource(_) => {
            // A type shared with a linked interface must be the same type
            // there and here.
            let ty = match item {
                "pollable" => ResourceType::host::<DynPollable>(),
                "input-stream" => ResourceType::host::<DynInputStream>(),
                "output-stream" => ResourceType::host::<DynOutputStream>(),
                // `wasi:http` imports it under the second name.
                "error" | "io-error" => ResourceType::host::<IoError>(),
                _ => ResourceType::host::<Unreachable>(),
            };
            // No function returns one, so there is never one to drop.
            instance.resource(item, ty, |_, _| Ok(()))
        }
        _ => Ok(()),
    }
}

/// Type of the resources only denied functions could create.
struct Unreachable;

/// Gives `wasi:io` the call's resource table.
struct Table;

impl HasData for Table {
    type Data<'a> = &'a mut ResourceTable;
}

/// Gives `wasi:filesystem/types` a [`FilesView`].
struct Files;

impl HasData for Files {
    type Data<'a> = FilesView<'a>;
}

/// wasmtime's filesystem without what the hash of a granted folder does not
/// cover (spec 07, Design 5): times, link counts, sizes of directories,
/// inode-derived numbers and the order a filesystem lists names in.
///
/// Everything else goes to wasmtime unchanged, which enforces the read-only
/// access and keeps paths inside the granted folder.
struct FilesView<'a> {
    wasi: WasiFilesystemCtxView<'a>,
    identities: &'a mut HashMap<(u64, u64), u64>,
    listings: &'a mut HashMap<u32, VecDeque<DirectoryEntry>>,
}

/// Removes from `stat` what depends on the machine.
fn portable(stat: DescriptorStat) -> DescriptorStat {
    DescriptorStat {
        link_count: 1,
        size: match stat.type_ {
            DescriptorType::Directory => 0,
            _ => stat.size,
        },
        data_access_timestamp: None,
        data_modification_timestamp: None,
        status_change_timestamp: None,
        ..stat
    }
}

impl FilesView<'_> {
    /// Replaces a metadata hash by the file's number: 1 for the first file
    /// the tool asked about, 2 for the second, and so on.
    fn number(&mut self, hash: MetadataHashValue) -> MetadataHashValue {
        let next = self.identities.len() as u64 + 1;
        let number = self
            .identities
            .entry((hash.lower, hash.upper))
            .or_insert(next);
        MetadataHashValue {
            lower: *number,
            upper: 0,
        }
    }

    /// Reads every entry left in `stream`.
    fn drain(&mut self, stream: u32) -> FsResult<Vec<DirectoryEntry>> {
        let mut entries = Vec::new();
        while let Some(entry) = self
            .wasi
            .read_directory_entry(Resource::new_borrow(stream))?
        {
            entries.push(entry);
        }
        Ok(entries)
    }
}

impl types::Host for FilesView<'_> {
    fn convert_error_code(&mut self, error: FsError) -> wasmtime::Result<ErrorCode> {
        types::Host::convert_error_code(&mut self.wasi, error)
    }

    fn filesystem_error_code(
        &mut self,
        error: Resource<IoError>,
    ) -> wasmtime::Result<Option<ErrorCode>> {
        types::Host::filesystem_error_code(&mut self.wasi, error)
    }
}

impl HostDirectoryEntryStream for FilesView<'_> {
    fn read_directory_entry(
        &mut self,
        stream: Resource<DirectoryEntryStream>,
    ) -> FsResult<Option<DirectoryEntry>> {
        let listing = self.listings.get_mut(&stream.rep());
        Ok(listing.and_then(VecDeque::pop_front))
    }

    fn drop(&mut self, stream: Resource<DirectoryEntryStream>) -> wasmtime::Result<()> {
        self.listings.remove(&stream.rep());
        HostDirectoryEntryStream::drop(&mut self.wasi, stream)
    }
}

impl HostDescriptor for FilesView<'_> {
    fn read_directory(
        &mut self,
        fd: Resource<Descriptor>,
    ) -> FsResult<Resource<DirectoryEntryStream>> {
        let stream = self.wasi.read_directory(fd)?;
        match self.drain(stream.rep()) {
            Ok(mut entries) => {
                entries.sort_unstable_by(|a, b| a.name.cmp(&b.name));
                self.listings.insert(stream.rep(), entries.into());
                Ok(stream)
            }
            Err(error) => {
                HostDirectoryEntryStream::drop(&mut self.wasi, stream).map_err(FsError::trap)?;
                Err(error)
            }
        }
    }

    fn stat(&mut self, fd: Resource<Descriptor>) -> FsResult<DescriptorStat> {
        self.wasi.stat(fd).map(portable)
    }

    fn stat_at(
        &mut self,
        fd: Resource<Descriptor>,
        flags: PathFlags,
        path: String,
    ) -> FsResult<DescriptorStat> {
        self.wasi.stat_at(fd, flags, path).map(portable)
    }

    fn metadata_hash(&mut self, fd: Resource<Descriptor>) -> FsResult<MetadataHashValue> {
        let hash = self.wasi.metadata_hash(fd)?;
        Ok(self.number(hash))
    }

    fn metadata_hash_at(
        &mut self,
        fd: Resource<Descriptor>,
        flags: PathFlags,
        path: String,
    ) -> FsResult<MetadataHashValue> {
        let hash = self.wasi.metadata_hash_at(fd, flags, path)?;
        Ok(self.number(hash))
    }

    // The rest is passed on unchanged.

    fn advise(
        &mut self,
        fd: Resource<Descriptor>,
        offset: Filesize,
        len: Filesize,
        advice: Advice,
    ) -> FsResult<()> {
        self.wasi.advise(fd, offset, len, advice)
    }

    fn sync_data(&mut self, fd: Resource<Descriptor>) -> FsResult<()> {
        self.wasi.sync_data(fd)
    }

    fn get_flags(&mut self, fd: Resource<Descriptor>) -> FsResult<DescriptorFlags> {
        self.wasi.get_flags(fd)
    }

    fn get_type(&mut self, fd: Resource<Descriptor>) -> FsResult<DescriptorType> {
        self.wasi.get_type(fd)
    }

    fn set_size(&mut self, fd: Resource<Descriptor>, size: Filesize) -> FsResult<()> {
        self.wasi.set_size(fd, size)
    }

    fn set_times(
        &mut self,
        fd: Resource<Descriptor>,
        accessed: NewTimestamp,
        modified: NewTimestamp,
    ) -> FsResult<()> {
        self.wasi.set_times(fd, accessed, modified)
    }

    fn read(
        &mut self,
        fd: Resource<Descriptor>,
        len: Filesize,
        offset: Filesize,
    ) -> FsResult<(Vec<u8>, bool)> {
        self.wasi.read(fd, len, offset)
    }

    fn write(
        &mut self,
        fd: Resource<Descriptor>,
        buffer: Vec<u8>,
        offset: Filesize,
    ) -> FsResult<Filesize> {
        self.wasi.write(fd, buffer, offset)
    }

    fn sync(&mut self, fd: Resource<Descriptor>) -> FsResult<()> {
        self.wasi.sync(fd)
    }

    fn create_directory_at(&mut self, fd: Resource<Descriptor>, path: String) -> FsResult<()> {
        self.wasi.create_directory_at(fd, path)
    }

    fn set_times_at(
        &mut self,
        fd: Resource<Descriptor>,
        flags: PathFlags,
        path: String,
        accessed: NewTimestamp,
        modified: NewTimestamp,
    ) -> FsResult<()> {
        self.wasi.set_times_at(fd, flags, path, accessed, modified)
    }

    fn link_at(
        &mut self,
        fd: Resource<Descriptor>,
        old_flags: PathFlags,
        old_path: String,
        new_fd: Resource<Descriptor>,
        new_path: String,
    ) -> FsResult<()> {
        self.wasi.link_at(fd, old_flags, old_path, new_fd, new_path)
    }

    fn open_at(
        &mut self,
        fd: Resource<Descriptor>,
        path_flags: PathFlags,
        path: String,
        open_flags: OpenFlags,
        flags: DescriptorFlags,
    ) -> FsResult<Resource<Descriptor>> {
        self.wasi.open_at(fd, path_flags, path, open_flags, flags)
    }

    fn drop(&mut self, fd: Resource<Descriptor>) -> wasmtime::Result<()> {
        HostDescriptor::drop(&mut self.wasi, fd)
    }

    fn readlink_at(&mut self, fd: Resource<Descriptor>, path: String) -> FsResult<String> {
        self.wasi.readlink_at(fd, path)
    }

    fn remove_directory_at(&mut self, fd: Resource<Descriptor>, path: String) -> FsResult<()> {
        self.wasi.remove_directory_at(fd, path)
    }

    fn rename_at(
        &mut self,
        fd: Resource<Descriptor>,
        old_path: String,
        new_fd: Resource<Descriptor>,
        new_path: String,
    ) -> FsResult<()> {
        self.wasi.rename_at(fd, old_path, new_fd, new_path)
    }

    fn symlink_at(
        &mut self,
        fd: Resource<Descriptor>,
        old_path: String,
        new_path: String,
    ) -> FsResult<()> {
        self.wasi.symlink_at(fd, old_path, new_path)
    }

    fn unlink_file_at(&mut self, fd: Resource<Descriptor>, path: String) -> FsResult<()> {
        self.wasi.unlink_file_at(fd, path)
    }

    fn read_via_stream(
        &mut self,
        fd: Resource<Descriptor>,
        offset: Filesize,
    ) -> FsResult<Resource<DynInputStream>> {
        self.wasi.read_via_stream(fd, offset)
    }

    fn write_via_stream(
        &mut self,
        fd: Resource<Descriptor>,
        offset: Filesize,
    ) -> FsResult<Resource<DynOutputStream>> {
        self.wasi.write_via_stream(fd, offset)
    }

    fn append_via_stream(
        &mut self,
        fd: Resource<Descriptor>,
    ) -> FsResult<Resource<DynOutputStream>> {
        self.wasi.append_via_stream(fd)
    }

    fn is_same_object(
        &mut self,
        a: Resource<Descriptor>,
        b: Resource<Descriptor>,
    ) -> wasmtime::Result<bool> {
        self.wasi.is_same_object(a, b)
    }
}

#[cfg(test)]
mod tests {
    use filesystem::preopens::Host as _;

    use super::*;

    #[test]
    fn open_files_are_limited() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("f"), "x").unwrap();
        let folder = LoadedFolder {
            host: dir.path().to_path_buf(),
            path: "data".into(),
            hash: String::new(),
        };
        let mut host = Host::new(&[folder], 64).unwrap();
        let (root, _) = host.filesystem().get_directories().unwrap().remove(0);
        let mut open = || {
            host.files().open_at(
                Resource::new_borrow(root.rep()),
                PathFlags::empty(),
                "f".into(),
                OpenFlags::empty(),
                DescriptorFlags::READ,
            )
        };
        for _ in 0..MAX_OPEN {
            open().unwrap();
        }
        // Not an error code, which the tool could go on from.
        let error = open().unwrap_err();
        assert!(error.downcast_ref().is_none(), "{error:?}");
    }
}
