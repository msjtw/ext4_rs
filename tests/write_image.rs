use ext4_rs::{BlockDevice, Ext4, BLOCK_SIZE};
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
use std::{
    fs::{File, OpenOptions},
    os::unix::fs::FileExt,
    process::Command,
    sync::Arc,
};

struct Image(File, AtomicUsize);

impl BlockDevice for Image {
    fn read_offset(&self, offset: usize) -> Result<Vec<u8>, ext4_rs::Ext4Error> {
        self.1.fetch_add(1, Relaxed);
        let mut bytes = vec![0; BLOCK_SIZE];
        self.0
            .read_exact_at(&mut bytes, offset as u64)
            .map_err(|_| ext4_rs::Errno::EIO)?;
        Ok(bytes)
    }

    fn write_offset(&self, offset: usize, bytes: &[u8]) -> Result<(), ext4_rs::Ext4Error> {
        self.1.fetch_add(1, Relaxed);
        self.0
            .write_all_at(bytes, offset as u64)
            .map_err(|_| ext4_rs::Errno::EIO.into())
    }
}

#[test]
fn create_overwrite_and_reopen() {
    let path = std::env::temp_dir().join(format!("ext4-write-{}.img", std::process::id()));
    let file = OpenOptions::new()
        .create_new(true)
        .read(true)
        .write(true)
        .open(&path)
        .unwrap();
    file.set_len(32 << 20).unwrap();
    assert!(Command::new("mkfs.ext4")
        .args([
            "-q",
            "-F",
            "-b",
            "4096",
            "-I",
            "256",
            "-O",
            "none,extent,filetype,sparse_super,large_file,64bit",
            "-E",
            "lazy_itable_init=0"
        ])
        .arg(&path)
        .status()
        .unwrap()
        .success());
    let device = Arc::new(Image(file, AtomicUsize::new(0)));
    let fs = Ext4::open(device.clone()).unwrap();
    let inode = fs.create(2, "created", 0o100644).unwrap().inode_num;
    let mut expected = vec![0x51; 3 * BLOCK_SIZE + 1];
    assert_eq!(fs.write_at(inode, 0, &expected).unwrap(), expected.len());
    assert_eq!(fs.write_at(inode, 7, b"xyz").unwrap(), 3);
    expected[7..10].copy_from_slice(b"xyz");
    fs.truncate_inode(&mut fs.get_inode_ref(inode).unwrap(), 13)
        .unwrap();
    expected.truncate(13);
    expected.resize(2 * BLOCK_SIZE + 9, 0);
    assert_eq!(fs.write_at(inode, expected.len(), b"end").unwrap(), 3);
    expected.extend_from_slice(b"end");
    assert!(fs.write_at(inode, usize::MAX, b"!").is_err());
    let old = fs.create(2, "old-path", 0o100600).unwrap().inode_num;
    let new = fs
        .create_with_time(2, "new-path", 0o100600, 4)
        .unwrap()
        .inode_num;
    for inode in [old, new] {
        fs.write_at(inode, 0, b"seed").unwrap();
    }
    let old_count = |append: bool| {
        device.1.store(0, Relaxed);
        let start = if append {
            fs.get_inode_ref(old).unwrap().inode.size() as usize
        } else {
            0
        };
        fs.write_at(old, start, b"!").unwrap();
        let mut inode = fs.get_inode_ref(old).unwrap();
        inode.inode.set_mtime(6);
        inode.inode.set_ctime(6);
        fs.write_back_inode(&mut inode).unwrap();
        device.1.load(Relaxed)
    };
    for (offset, start) in [(Some(0), 0), (None, 4)] {
        let before = old_count(offset.is_none());
        device.1.store(0, Relaxed);
        assert_eq!(
            fs.write_at_with_time(new, offset, b"!", 6).unwrap(),
            (1, start + 1)
        );
        let after = device.1.load(Relaxed);
        assert!(after < before, "{offset:?}: {before} -> {after}");
    }
    let mut node = fs.get_inode_ref(new).unwrap();
    assert_eq!(node.inode.mode, 0o100600);
    assert_eq!(node.inode.mtime, 6);
    assert_eq!(node.inode.size(), 5);
    fs.truncate_inode_with_time(&mut node, 2, 8).unwrap();
    let node = fs.get_inode_ref(new).unwrap();
    assert_eq!(node.inode.size(), 2);
    assert_eq!(node.inode.ctime, 8);
    let filler = fs.create(2, "filler", 0o100600).unwrap().inode_num;
    let payload = vec![0x5a; 32 << 20];
    let copied = fs.write_at(filler, 0, &payload).unwrap();
    assert!(copied > 0 && copied < payload.len());
    assert_eq!(
        fs.get_inode_ref(filler).unwrap().inode.size(),
        copied as u64
    );
    assert_eq!(
        fs.write_at(filler, copied, b"!").unwrap_err().error(),
        ext4_rs::Errno::ENOSPC
    );
    drop(fs);
    device.0.sync_all().unwrap();
    let fs = Ext4::open(device).unwrap();
    let mut actual = vec![0; expected.len() + 1];
    assert_eq!(fs.read_at(inode, 0, &mut actual).unwrap(), expected.len());
    assert_eq!(&actual[..expected.len()], expected);
    drop(fs);
    assert!(
        Command::new("e2fsck")
            .arg("-fn")
            .arg(&path)
            .status()
            .unwrap()
            .success(),
        "{}",
        path.display()
    );
    std::fs::remove_file(path).unwrap();
}

// Fail exactly one transfer. Subsequent transfers count as a test failure even
// if the caller eventually returns EIO.
struct FaultImage {
    bytes: std::sync::Mutex<Vec<u8>>,
    calls: std::sync::atomic::AtomicUsize,
    fail_at: usize,
}

impl FaultImage {
    fn transfer(&self) -> Result<(), ext4_rs::Ext4Error> {
        let n = self
            .calls
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        assert!(
            n <= self.fail_at,
            "continued after failed transfer {}",
            self.fail_at
        );
        if n == self.fail_at {
            Err(ext4_rs::Errno::EIO.into())
        } else {
            Ok(())
        }
    }
}

impl BlockDevice for FaultImage {
    fn read_offset(&self, offset: usize) -> Result<Vec<u8>, ext4_rs::Ext4Error> {
        self.transfer()?;
        Ok(self.bytes.lock().unwrap()[offset..offset + BLOCK_SIZE].to_vec())
    }
    fn write_offset(&self, offset: usize, data: &[u8]) -> Result<(), ext4_rs::Ext4Error> {
        self.transfer()?;
        self.bytes.lock().unwrap()[offset..offset + data.len()].copy_from_slice(data);
        Ok(())
    }
}

#[test]
fn io_failure_stops_each_operation() {
    let path = std::env::temp_dir().join(format!("ext4-fault-{}.img", std::process::id()));
    File::create_new(&path).unwrap().set_len(4 << 20).unwrap();
    assert!(Command::new("mkfs.ext4")
        .args([
            "-q",
            "-F",
            "-b",
            "4096",
            "-I",
            "256",
            "-O",
            "none,extent,filetype,sparse_super,large_file,64bit"
        ])
        .arg(&path)
        .status()
        .unwrap()
        .success());
    let original = std::fs::read(&path).unwrap();
    std::fs::remove_file(path).unwrap();
    let exercise = |device| -> Result<(), ext4_rs::Ext4Error> {
        let fs = Ext4::open(device)?;
        let inode = fs.create(2, "file", 0o100600)?.inode_num;
        fs.write_at(inode, 0, &[7; BLOCK_SIZE + 1])?;
        fs.read_at(inode, 1, &mut [0; 11])?;
        fs.truncate_inode(&mut fs.get_inode_ref(inode)?, 0)?;
        Ok(())
    };
    for fail_at in 0.. {
        let device = Arc::new(FaultImage {
            bytes: std::sync::Mutex::new(original.clone()),
            calls: 0.into(),
            fail_at,
        });
        match exercise(device) {
            Ok(()) => break,
            Err(e) => assert_eq!(e.error(), ext4_rs::Errno::EIO),
        }
    }
}
