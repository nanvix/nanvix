// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

// Command gen writes the layers of the test image of nanvix-shim-standalone as the windows-lcow
// snapshotter of containerd stores them: the tar archive of each layer converted with the tar2ext4
// of hcsshim, with the options of the lcow differ of containerd (whiteouts converted to their
// overlayfs form, VHD footer appended), to <layer>/layer.vhd in the directory that its argument
// names. Run it with generate.sh, which pins the version of hcsshim.
package main

import (
	"archive/tar"
	"bytes"
	"fmt"
	"os"
	"path/filepath"
	"strings"
	"time"

	"github.com/Microsoft/hcsshim/ext4/tar2ext4"
)

// maxLcowVhdSize is the maximum size of a layer, as the lcow differ of containerd sets it.
const maxLcowVhdSize = 128 * 1024 * 1024 * 1024

// entry is an entry of a layer: the header of its tar archive, and its contents.
type entry struct {
	header  tar.Header
	content string
}

func dir(name string) entry {
	return entry{header: tar.Header{Typeflag: tar.TypeDir, Name: name, Mode: 0o755}}
}

func file(name string, content string) entry {
	header := tar.Header{Typeflag: tar.TypeReg, Name: name, Mode: 0o644, Size: int64(len(content))}
	return entry{header: header, content: content}
}

// link returns a link of type typeflag (tar.TypeSymlink or tar.TypeLink) to target.
func link(typeflag byte, name string, target string) entry {
	return entry{header: tar.Header{Typeflag: typeflag, Name: name, Linkname: target, Mode: 0o777}}
}

// whiteout deletes the entry name of the directory dir from the lower layers, as OCI layers do:
// with an empty file named after it, with the .wh. prefix. The name .wh..wh..opq instead makes the
// directory opaque, which hides its entries in the lower layers.
func whiteout(dir string, name string) entry {
	return file(dir+".wh."+name, "")
}

// pattern returns size bytes that differ from one block of the file system to the next, so that a
// test can tell blocks that a reader misplaces.
func pattern(size int) string {
	var data strings.Builder
	for i := 0; i < size; i++ {
		data.WriteByte(byte(i % 251))
	}
	return data.String()
}

// layers returns the layers of the test image, bottom-most first: layer0, layer1, and layer2.
func layers() [][]entry {
	bottom := []entry{
		dir("initrd/"),
		file("initrd/app.elf", "app v0"),
		file("initrd/tool.elf", "tool v0"),
		dir("etc/"),
		file("etc/hosts", "hosts"),
		dir("ramfs/"),
		dir("ramfs/lib/"),
		file("ramfs/lib/libc.so", pattern(3*4096+100)),
		link(tar.TypeSymlink, "ramfs/link", "lib/libc.so"),
		dir("ramfs/data/"),
		file("ramfs/data/config.txt", "config v0"),
		file("ramfs/data/stale.txt", "stale"),
		dir("ramfs/cache/"),
		file("ramfs/cache/a.bin", "a"),
		dir("ramfs/cache/sub/"),
		file("ramfs/cache/sub/b.bin", "b"),
		dir("ramfs/opt/"),
		file("ramfs/opt/old.txt", "old"),
		dir("ramfs/gone/"),
		file("ramfs/gone/x.txt", "x"),
		dir("ramfs/dev/"),
		file("ramfs/dev/null", "not a device"),
		dir("ramfs/many/"),
	}
	// Enough entries for the directory to span two blocks.
	for i := 0; i < 100; i++ {
		name := fmt.Sprintf("ramfs/many/entry-with-a-reasonably-long-name-%03d", i)
		bottom = append(bottom, file(name, ""))
	}

	// The extended attribute fills the space for extended attributes in the inode of the
	// directory, so that tar2ext4 writes the one that makes it opaque to a block.
	padded := dir("ramfs/opt/")
	padded.header.PAXRecords = map[string]string{
		"SCHILY.xattr.security.padding": strings.Repeat("p", 56),
	}
	middle := []entry{
		file("initrd/app.elf", "app v1"),
		whiteout("ramfs/data/", "stale.txt"),
		file("ramfs/data/new.txt", "new"),
		dir("ramfs/cache/"),
		whiteout("ramfs/cache/", ".wh..opq"),
		file("ramfs/cache/c.bin", "c"),
		padded,
		whiteout("ramfs/opt/", ".wh..opq"),
		file("ramfs/opt/new.txt", "new opt"),
	}

	device := tar.Header{Typeflag: tar.TypeChar, Name: "ramfs/dev/null", Mode: 0o666}
	device.Devmajor, device.Devminor = 1, 3
	top := []entry{
		whiteout("initrd/", "tool.elf"),
		whiteout("ramfs/", "gone"),
		{header: device},
		file("ramfs/data/config.txt", "config v2"),
		link(tar.TypeLink, "ramfs/data/hard.txt", "ramfs/data/config.txt"),
		file("ramfs/lib/libm.so", "libm"),
	}

	return [][]entry{bottom, middle, top}
}

// convert writes entries as a tar archive, and converts it to the file at path, as the lcow differ
// of containerd does.
func convert(entries []entry, path string) error {
	var archive bytes.Buffer
	writer := tar.NewWriter(&archive)
	for _, entry := range entries {
		header := entry.header
		// The layers do not depend on the time at which they are generated.
		header.ModTime = time.Unix(1700000000, 0)
		header.Format = tar.FormatPAX
		if err := writer.WriteHeader(&header); err != nil {
			return err
		}
		if _, err := writer.Write([]byte(entry.content)); err != nil {
			return err
		}
	}
	if err := writer.Close(); err != nil {
		return err
	}

	if err := os.MkdirAll(filepath.Dir(path), 0o755); err != nil {
		return err
	}
	out, err := os.Create(path)
	if err != nil {
		return err
	}
	defer out.Close()
	return tar2ext4.Convert(&archive, out, tar2ext4.ConvertWhiteout, tar2ext4.AppendVhdFooter,
		tar2ext4.MaximumDiskSize(maxLcowVhdSize))
}

func main() {
	if len(os.Args) != 2 {
		fmt.Fprintln(os.Stderr, "usage: gen <output directory>")
		os.Exit(2)
	}
	for index, entries := range layers() {
		path := filepath.Join(os.Args[1], fmt.Sprintf("layer%d", index), "layer.vhd")
		if err := convert(entries, path); err != nil {
			fmt.Fprintf(os.Stderr, "gen: %s: %v\n", path, err)
			os.Exit(1)
		}
	}
}
