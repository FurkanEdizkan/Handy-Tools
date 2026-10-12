package archive

import (
	"compress/gzip"
	"context"
	"io"
	"os"
	"path/filepath"
	"sort"
	"strings"
	"testing"

	"github.com/klauspost/compress/zstd"
	"github.com/ulikunitz/xz"

	"github.com/furkandedizkan/handy-tools/internal/tools"
)

func gzWrap(w io.Writer) (io.WriteCloser, error) { return gzip.NewWriter(w), nil }

// smartExtract runs a Smart extraction into the archive's own directory and
// fails the test on a terminal error.
func smartExtract(t *testing.T, src string) {
	t.Helper()
	progress := collect(Extract(context.Background(), ExtractRequest{Source: src, Smart: true}))
	if last := progress[len(progress)-1]; last.Err != nil {
		t.Fatalf("extract %s: %v", src, last.Err)
	}
}

func listDir(t *testing.T, dir string) []string {
	t.Helper()
	entries, err := os.ReadDir(dir)
	if err != nil {
		t.Fatal(err)
	}
	var names []string
	for _, e := range entries {
		names = append(names, e.Name())
	}
	sort.Strings(names)
	return names
}

func readFile(t *testing.T, path string) string {
	t.Helper()
	b, err := os.ReadFile(path)
	if err != nil {
		t.Fatal(err)
	}
	return string(b)
}

func TestSmartExtractMultiEntryGetsStemFolderThenUnique(t *testing.T) {
	dir := t.TempDir()
	src := filepath.Join(dir, "bundle.tar.gz")
	writeTarWrapped(t, src, map[string]string{"a.txt": "A", "b.txt": "B"}, gzWrap)

	smartExtract(t, src)
	smartExtract(t, src)

	if got, want := strings.Join(listDir(t, dir), ","), "bundle,bundle-1,bundle.tar.gz"; got != want {
		t.Fatalf("dir = %s, want %s", got, want)
	}
	if readFile(t, filepath.Join(dir, "bundle-1", "b.txt")) != "B" {
		t.Fatal("second extraction content mismatch")
	}
}

func TestSmartExtractSingleTopLevelDirIsNotNested(t *testing.T) {
	dir := t.TempDir()
	src := makeZip(t, dir, map[string]string{"proj/readme.md": "hi", "proj/src/main.go": "package main"})

	smartExtract(t, src)

	if got := strings.Join(listDir(t, dir), ","); got != "in.zip,proj" {
		t.Fatalf("dir = %s, want in.zip,proj", got)
	}
	if readFile(t, filepath.Join(dir, "proj", "src", "main.go")) != "package main" {
		t.Fatal("content mismatch")
	}
}

func TestSmartExtractBareStreams(t *testing.T) {
	cases := map[string]func(io.Writer) (io.WriteCloser, error){
		"notes.txt.gz":  gzWrap,
		"notes.txt.xz":  func(w io.Writer) (io.WriteCloser, error) { return xz.NewWriter(w) },
		"notes.txt.zst": func(w io.Writer) (io.WriteCloser, error) { return zstd.NewWriter(w) },
	}
	for name, wrap := range cases {
		t.Run(name, func(t *testing.T) {
			dir := t.TempDir()
			src := filepath.Join(dir, name)
			f, err := os.Create(src)
			if err != nil {
				t.Fatal(err)
			}
			w, err := wrap(f)
			if err != nil {
				t.Fatal(err)
			}
			_, _ = w.Write([]byte("plain text"))
			_ = w.Close()
			_ = f.Close()

			if f := detectFormat(src); tarOf[f] == 0 {
				t.Fatalf("detected %s, want a bare stream format", f)
			}
			smartExtract(t, src)
			if readFile(t, filepath.Join(dir, "notes.txt")) != "plain text" {
				t.Fatal("content mismatch")
			}
		})
	}
}

func TestSniffsTarGzWithoutExtension(t *testing.T) {
	dir := t.TempDir()
	src := filepath.Join(dir, "download")
	writeTarWrapped(t, src, map[string]string{"x.txt": "X", "y.txt": "Y"}, gzWrap)

	if f := detectFormat(src); f != FormatTarGz {
		t.Fatalf("detected %s, want tar.gz", f)
	}
	smartExtract(t, src)
	if readFile(t, filepath.Join(dir, "download-1", "x.txt")) != "X" {
		// "download" is taken by the archive itself, so the folder is download-1.
		t.Fatalf("dir = %v", listDir(t, dir))
	}
}

func TestSmartExtractFailureLeavesNoStaging(t *testing.T) {
	dir := t.TempDir()
	src := filepath.Join(dir, "broken.tar.gz")
	writeTarWrapped(t, src, map[string]string{"a.txt": strings.Repeat("A", 4096)}, gzWrap)
	b, err := os.ReadFile(src)
	if err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(src, b[:len(b)/2], 0o644); err != nil { // truncate mid-stream
		t.Fatal(err)
	}

	progress := collect(Extract(context.Background(), ExtractRequest{Source: src, Smart: true}))
	if progress[len(progress)-1].Err == nil {
		t.Fatal("expected an error for a truncated archive")
	}
	if got := strings.Join(listDir(t, dir), ","); got != "broken.tar.gz" {
		t.Fatalf("leftovers after failure: %s", got)
	}
}

func TestExtractNonArchiveIsUnsupportedInput(t *testing.T) {
	dir := t.TempDir()
	src := filepath.Join(dir, "photo.png")
	if err := os.WriteFile(src, []byte("not an archive"), 0o644); err != nil {
		t.Fatal(err)
	}
	progress := collect(Extract(context.Background(), ExtractRequest{Source: src, Smart: true}))
	last := progress[len(progress)-1]
	if last.Err == nil || last.Err.Code != tools.CodeUnsupportedInput {
		t.Fatalf("got %+v, want UNSUPPORTED_INPUT", last.Err)
	}
	if got := strings.Join(listDir(t, dir), ","); got != "photo.png" {
		t.Fatalf("leftovers: %s", got)
	}
}
