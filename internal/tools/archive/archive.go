// Package archive inspects, extracts and creates archives. Pure Go is used
// for zip / tar / gz / bz2 / zstd / xz. RAR and 7z (including multi-part
// volumes) are delegated to the system "unrar" and "7z" binaries when present.
package archive

import (
	"archive/tar"
	"archive/zip"
	"bufio"
	"bytes"
	"compress/bzip2"
	"compress/gzip"
	"context"
	"errors"
	"fmt"
	"io"
	"os"
	"os/exec"
	"path/filepath"
	"regexp"
	"sort"
	"strings"
	"time"

	"github.com/klauspost/compress/zstd"
	"github.com/ulikunitz/xz"

	"github.com/furkandedizkan/handy-tools/internal/tools"
	"github.com/furkandedizkan/handy-tools/internal/tools/sysdep"
)

// Format enumerates the archive types Handy Tools understands.
type Format int

const (
	FormatUnknown Format = iota
	FormatZip
	FormatTar
	FormatTarGz
	FormatTarBz2
	FormatTarZst
	FormatRar
	FormatSevenZ
	FormatTarXz
	// Bare compressed streams (a single file, no tar inside): notes.txt.gz.
	FormatGz
	FormatBz2
	FormatXz
	FormatZst
)

func (f Format) String() string {
	return [...]string{"unknown", "zip", "tar", "tar.gz", "tar.bz2", "tar.zst", "rar", "7z", "tar.xz", "gz", "bz2", "xz", "zst"}[f]
}

// Inspection is the result of Inspect.
type Inspection struct {
	Format          Format
	MultiPart       bool
	DetectedParts   []string // absolute paths in volume order
	MissingParts    []string // expected filenames not found
	UncompressedSz  int64    // best effort; -1 if unknown
	EntryCount      int      // best effort; -1 if unknown
	RequiresPwd     bool
	RequiresBinary  string // "" if pure Go can handle it
	BinaryAvailable bool
	Issues          []tools.PathIssue // preflight: source missing/unreadable
}

// Inspect describes an archive without extracting it. For multi-part archives
// it walks the directory looking for sibling parts. Use the result to confirm
// with the user before kicking off Extract.
//
// When the source path can't be stat'd, the error is returned (so existing
// callers that bubble it still fail-closed) AND the returned *Inspection is
// non-nil with a populated Issues slice so callers that prefer structured
// preflight info don't need to errors.Is the raw error.
func Inspect(_ context.Context, source string) (*Inspection, error) {
	ins, err := inspect(source, true)
	if err != nil {
		return &Inspection{
			Format:         detectFormat(source),
			UncompressedSz: -1,
			EntryCount:     -1,
			Issues: []tools.PathIssue{{
				Path:   source,
				Code:   tools.ClassifyFSError(err),
				Detail: err.Error(),
			}},
		}, err
	}
	return ins, nil
}

// inspect is the shared implementation. summary controls whether the
// zip central directory is read end-to-end to populate EntryCount /
// UncompressedSz — Extract doesn't need either of those, so calling it with
// summary=false saves one full re-read of the central directory in the
// common Extract path. The Inspect-the-archive CLI verb passes summary=true
// to preserve the existing user-facing output.
func inspect(source string, summary bool) (*Inspection, error) {
	info, err := os.Stat(source)
	if err != nil {
		return nil, err
	}
	if info.IsDir() {
		return nil, fmt.Errorf("inspect: %s is a directory, expected a file", source)
	}

	ins := &Inspection{
		Format:         detectFormat(source),
		UncompressedSz: -1,
		EntryCount:     -1,
		DetectedParts:  []string{source},
	}
	switch ins.Format {
	case FormatRar:
		ins.RequiresBinary = "unrar"
		ins.BinaryAvailable = sysdep.Lookup("unrar").Found
		parts, missing := findRarParts(source)
		if len(parts) > 1 {
			ins.MultiPart = true
			ins.DetectedParts = parts
			ins.MissingParts = missing
		}
	case FormatSevenZ:
		ins.RequiresBinary = "7z"
		ins.BinaryAvailable = sysdep.Lookup("7z").Found
		parts, missing := findSevenZParts(source)
		if len(parts) > 1 {
			ins.MultiPart = true
			ins.DetectedParts = parts
			ins.MissingParts = missing
		}
	case FormatZip:
		if summary {
			count, size, err := summarizeZip(source)
			if err == nil {
				ins.EntryCount = count
				ins.UncompressedSz = size
			}
		}
	}
	return ins, nil
}

// ExtractRequest describes an extraction job.
type ExtractRequest struct {
	Source        string
	Parts         []string // optional; if empty, inferred via Inspect
	Destination   string
	Password      string
	Overwrite     bool
	AutoMultiPart bool // when true, multi-part archives proceed without confirmation
	// Smart treats Destination as a parent directory (default: the archive's
	// own directory) and extracts into a fresh folder there: <stem>/ for a
	// multi-entry archive, or the single top-level entry itself so a
	// foo.zip holding foo/ doesn't land at foo/foo/. Names never clobber
	// (foo-1/, ...), and a failed run leaves nothing behind.
	Smart bool
}

// Extract performs the extraction. Multi-part archives where AutoMultiPart is
// false will return an ABORTED error if the caller didn't pre-confirm by
// supplying the Parts slice — the TUI calls Inspect first, asks the user, then
// passes Parts back in.
func Extract(ctx context.Context, req ExtractRequest) <-chan tools.Progress {
	ch := make(chan tools.Progress, 8)
	go func() {
		defer close(ch)
		started := time.Now()
		emit := func(p tools.Progress) {
			p.Tool = "archive"
			p.Action = "extract"
			p.StartedAt = started
			if p.CurrentItem == "" {
				p.CurrentItem = filepath.Base(req.Source)
			}
			select {
			case <-ctx.Done():
			case ch <- p:
			}
		}

		if req.Smart && req.Destination == "" {
			req.Destination = filepath.Dir(req.Source)
		}
		if err := os.MkdirAll(req.Destination, 0o755); err != nil {
			emit(tools.Progress{Completed: true, Err: &tools.Error{
				Code: tools.ClassifyFSError(err), Message: "create destination", Detail: err.Error()},
			})
			return
		}

		// Extract doesn't consume EntryCount / UncompressedSz, so use the
		// light variant — for zip archives this skips a full re-read of the
		// central directory, leaving the one zip.OpenReader call inside
		// extractZip as the sole disk pass.
		ins, err := inspect(req.Source, false)
		if err != nil {
			emit(tools.Progress{Completed: true, Err: &tools.Error{
				Code: tools.ClassifyFSError(err), Message: "inspect failed", Detail: err.Error()},
			})
			return
		}

		if ins.Format == FormatUnknown {
			emit(tools.Progress{Completed: true, Err: &tools.Error{
				Code:    tools.CodeUnsupportedInput,
				Message: "not a recognised archive",
				Detail:  "supported: zip, tar, tar.gz/bz2/xz/zst, .gz/.bz2/.xz/.zst, rar, 7z",
			}})
			return
		}
		if ins.MultiPart && len(ins.MissingParts) > 0 {
			emit(tools.Progress{Completed: true, Err: &tools.Error{
				Code:    tools.CodeBadRequest,
				Message: "multi-part archive is missing volumes",
				Detail:  strings.Join(ins.MissingParts, ", "),
			}})
			return
		}
		if ins.MultiPart && !req.AutoMultiPart && len(req.Parts) == 0 {
			emit(tools.Progress{Completed: true, Err: &tools.Error{
				Code:    tools.CodeAborted,
				Message: "multi-part archive requires confirmation",
				Detail:  fmt.Sprintf("%d volumes detected; pass them in req.Parts or set AutoMultiPart", len(ins.DetectedParts)),
			}})
			return
		}

		parent := req.Destination
		if req.Smart {
			tmp, err := os.MkdirTemp(parent, "."+filepath.Base(req.Source)+".handy-partial-")
			if err != nil {
				emit(tools.Progress{Completed: true, Err: &tools.Error{
					Code: tools.ClassifyFSError(err), Message: "create staging directory", Detail: err.Error()},
				})
				return
			}
			// Removed on every exit path; after a successful finalize it is
			// either already renamed away or an empty husk.
			defer os.RemoveAll(tmp)
			req.Destination = tmp
		}

		emit(tools.Progress{Level: tools.SeverityInfo,
			Message: fmt.Sprintf("extracting %s archive into %s", ins.Format, parent)})

		switch ins.Format {
		case FormatZip:
			err = extractZip(ctx, req, emit)
		case FormatTar:
			err = extractTar(ctx, req, emit, plainOpener)
		case FormatTarGz:
			err = extractTar(ctx, req, emit, gzipOpener)
		case FormatTarBz2:
			err = extractTar(ctx, req, emit, bzip2Opener)
		case FormatTarZst:
			err = extractTar(ctx, req, emit, zstdOpener)
		case FormatTarXz:
			err = extractTar(ctx, req, emit, xzOpener)
		case FormatGz, FormatBz2, FormatXz, FormatZst:
			err = extractStream(ctx, req, emit, streamOpeners[ins.Format])
		case FormatRar:
			err = extractViaBinary(ctx, "unrar", []string{"x", "-y"}, req.Source, req.Destination, req.Password, emit)
		case FormatSevenZ:
			err = extractViaBinary(ctx, "7z", []string{"x", "-y"}, req.Source, req.Destination, req.Password, emit)
		default:
			err = fmt.Errorf("unsupported archive format: %s", ins.Format)
		}
		if err != nil {
			var terr *tools.Error
			if errors.As(err, &terr) {
				emit(tools.Progress{Completed: true, Err: terr})
			} else {
				emit(tools.Progress{Completed: true, Err: &tools.Error{
					Code: tools.ClassifyFSError(err), Message: "extract failed", Detail: err.Error(),
				}})
			}
			return
		}
		msg := "extraction complete"
		if req.Smart {
			final, err := finalizeSmart(req.Destination, parent, req.Source)
			if err != nil {
				emit(tools.Progress{Completed: true, Err: &tools.Error{
					Code: tools.ClassifyFSError(err), Message: "move extracted files into place", Detail: err.Error(),
				}})
				return
			}
			msg = "extracted to " + final
		}
		emit(tools.Progress{Completed: true, Fraction: 1, Level: tools.SeverityInfo, Message: msg})
	}()
	return ch
}

// ---- format detection -------------------------------------------------------

var (
	rarPartRE       = regexp.MustCompile(`(?i)\.part(\d+)\.rar$`)
	rarOldPartRE    = regexp.MustCompile(`(?i)\.r(\d+)$`)
	sevenZVolumeRE  = regexp.MustCompile(`(?i)\.7z\.(\d+)$`)
	zipFirstHeaders = [][]byte{{0x50, 0x4b, 0x03, 0x04}, {0x50, 0x4b, 0x05, 0x06}}
)

func detectFormat(path string) Format {
	lower := strings.ToLower(path)
	switch {
	case strings.HasSuffix(lower, ".zip"):
		return FormatZip
	case strings.HasSuffix(lower, ".tar"):
		return FormatTar
	case strings.HasSuffix(lower, ".tar.gz") || strings.HasSuffix(lower, ".tgz"):
		return FormatTarGz
	case strings.HasSuffix(lower, ".tar.bz2") || strings.HasSuffix(lower, ".tbz2"):
		return FormatTarBz2
	case strings.HasSuffix(lower, ".tar.zst") || strings.HasSuffix(lower, ".tzst"):
		return FormatTarZst
	case strings.HasSuffix(lower, ".tar.xz") || strings.HasSuffix(lower, ".txz"):
		return FormatTarXz
	case strings.HasSuffix(lower, ".rar") || rarOldPartRE.MatchString(lower):
		return FormatRar
	case strings.HasSuffix(lower, ".7z") || sevenZVolumeRE.MatchString(lower):
		return FormatSevenZ
	case strings.HasSuffix(lower, ".gz"):
		return resolveStream(path, FormatGz)
	case strings.HasSuffix(lower, ".bz2"):
		return resolveStream(path, FormatBz2)
	case strings.HasSuffix(lower, ".xz"):
		return resolveStream(path, FormatXz)
	case strings.HasSuffix(lower, ".zst"):
		return resolveStream(path, FormatZst)
	}
	return sniff(path)
}

func sniff(path string) Format {
	f, err := os.Open(path) //nolint:gosec
	if err != nil {
		return FormatUnknown
	}
	defer f.Close()
	head := make([]byte, 8)
	n, _ := io.ReadFull(f, head)
	head = head[:n]
	for _, sig := range zipFirstHeaders {
		if bytes.HasPrefix(head, sig) {
			return FormatZip
		}
	}
	if bytes.HasPrefix(head, []byte("Rar!")) {
		return FormatRar
	}
	if bytes.HasPrefix(head, []byte{0x37, 0x7a, 0xbc, 0xaf, 0x27, 0x1c}) {
		return FormatSevenZ
	}
	switch {
	case bytes.HasPrefix(head, []byte{0x1f, 0x8b}):
		return resolveStream(path, FormatGz)
	case bytes.HasPrefix(head, []byte("BZh")):
		return resolveStream(path, FormatBz2)
	case bytes.HasPrefix(head, []byte{0xfd, 0x37, 0x7a, 0x58, 0x5a, 0x00}):
		return resolveStream(path, FormatXz)
	case bytes.HasPrefix(head, []byte{0x28, 0xb5, 0x2f, 0xfd}):
		return resolveStream(path, FormatZst)
	}
	if _, err := f.Seek(0, io.SeekStart); err == nil && hasTarHeader(f) {
		return FormatTar
	}
	return FormatUnknown
}

// streamOpeners decodes each bare compressed-stream format; tarOf maps it to
// the tar format it becomes when the payload turns out to be a tarball.
var (
	streamOpeners = map[Format]tarOpener{
		FormatGz: gzipOpener, FormatBz2: bzip2Opener, FormatXz: xzOpener, FormatZst: zstdOpener,
	}
	tarOf = map[Format]Format{
		FormatGz: FormatTarGz, FormatBz2: FormatTarBz2, FormatXz: FormatTarXz, FormatZst: FormatTarZst,
	}
)

// resolveStream peeks inside a compressed stream: a tarball inside means the
// tar format (data.gz holding a tar extracts as a tree), anything else is a
// single compressed file.
func resolveStream(path string, bare Format) Format {
	f, err := os.Open(path) //nolint:gosec
	if err != nil {
		return bare
	}
	defer f.Close()
	r, err := streamOpeners[bare](f)
	if err != nil {
		return bare
	}
	if c, ok := r.(interface{ Close() }); ok { // zstd decoder owns goroutines
		defer c.Close()
	}
	if hasTarHeader(r) {
		return tarOf[bare]
	}
	return bare
}

// hasTarHeader reports whether r starts with a POSIX/GNU tar header ("ustar"
// magic at offset 257). Pre-POSIX v7 tars have no magic and read as a plain
// stream, which only matters when they also lack a .tar extension.
func hasTarHeader(r io.Reader) bool {
	block := make([]byte, 512)
	if _, err := io.ReadFull(r, block); err != nil {
		return false
	}
	return bytes.Equal(block[257:262], []byte("ustar"))
}

// findRarParts locates .partN.rar siblings (or .r00 / .r01 legacy style).
// It returns parts in volume order plus filenames that are expected but
// missing on disk.
func findRarParts(source string) (parts []string, missing []string) {
	dir := filepath.Dir(source)
	base := filepath.Base(source)
	if m := rarPartRE.FindStringSubmatch(base); m != nil {
		stem := base[:len(base)-len(m[0])]
		entries, err := os.ReadDir(dir)
		if err != nil {
			return []string{source}, nil
		}
		idxs := []int{}
		byIdx := map[int]string{}
		for _, e := range entries {
			n := e.Name()
			if !strings.HasPrefix(n, stem+".part") || !strings.HasSuffix(strings.ToLower(n), ".rar") {
				continue
			}
			if mm := rarPartRE.FindStringSubmatch(n); mm != nil {
				var i int
				_, _ = fmt.Sscanf(mm[1], "%d", &i)
				byIdx[i] = filepath.Join(dir, n)
				idxs = append(idxs, i)
			}
		}
		sort.Ints(idxs)
		for i, want := 0, 0; i < len(idxs); i++ {
			want++
			for want < idxs[i] {
				missing = append(missing, fmt.Sprintf("%s.part%d.rar", stem, want))
				want++
			}
		}
		for _, i := range idxs {
			parts = append(parts, byIdx[i])
		}
		return parts, missing
	}
	// Legacy .rNN scheme: <base>.rar, <base>.r00, <base>.r01...
	if strings.HasSuffix(strings.ToLower(base), ".rar") {
		stem := base[:len(base)-4]
		entries, _ := os.ReadDir(dir)
		extras := []string{}
		for _, e := range entries {
			n := e.Name()
			if rarOldPartRE.MatchString(n) && strings.HasPrefix(n, stem+".") {
				extras = append(extras, filepath.Join(dir, n))
			}
		}
		if len(extras) == 0 {
			return []string{source}, nil
		}
		sort.Strings(extras)
		return append([]string{source}, extras...), nil
	}
	return []string{source}, nil
}

func findSevenZParts(source string) (parts []string, missing []string) {
	dir := filepath.Dir(source)
	base := filepath.Base(source)
	m := sevenZVolumeRE.FindStringSubmatch(base)
	if m == nil {
		return []string{source}, nil
	}
	stem := base[:len(base)-len(m[0])]
	entries, _ := os.ReadDir(dir)
	idxs := []int{}
	byIdx := map[int]string{}
	for _, e := range entries {
		n := e.Name()
		if !strings.HasPrefix(n, stem+".7z.") {
			continue
		}
		if mm := sevenZVolumeRE.FindStringSubmatch(n); mm != nil {
			var i int
			_, _ = fmt.Sscanf(mm[1], "%d", &i)
			byIdx[i] = filepath.Join(dir, n)
			idxs = append(idxs, i)
		}
	}
	sort.Ints(idxs)
	for i, want := 0, 1; i < len(idxs); i++ {
		for want < idxs[i] {
			missing = append(missing, fmt.Sprintf("%s.7z.%03d", stem, want))
			want++
		}
		want++
	}
	for _, i := range idxs {
		parts = append(parts, byIdx[i])
	}
	return parts, missing
}

// ---- zip / tar extraction ---------------------------------------------------

func summarizeZip(path string) (count int, total int64, err error) {
	zr, err := zip.OpenReader(path)
	if err != nil {
		return 0, 0, err
	}
	defer zr.Close()
	for _, f := range zr.File {
		count++
		total += int64(f.UncompressedSize64) //nolint:gosec
	}
	return count, total, nil
}

type emitFn func(tools.Progress)

func extractZip(ctx context.Context, req ExtractRequest, emit emitFn) error {
	zr, err := zip.OpenReader(req.Source)
	if err != nil {
		return err
	}
	defer zr.Close()

	var totalBytes int64
	for _, f := range zr.File {
		totalBytes += int64(f.UncompressedSize64) //nolint:gosec
	}
	var done int64

	for i, f := range zr.File {
		if err := ctx.Err(); err != nil {
			return err
		}
		out, err := safeJoin(req.Destination, f.Name)
		if err != nil {
			return err
		}
		if f.FileInfo().IsDir() {
			if err := os.MkdirAll(out, f.Mode()); err != nil {
				return err
			}
			continue
		}
		if err := os.MkdirAll(filepath.Dir(out), 0o755); err != nil {
			return err
		}
		if !req.Overwrite {
			if _, err := os.Stat(out); err == nil {
				return fmt.Errorf("output exists: %s", out)
			}
		}
		rc, err := f.Open()
		if err != nil {
			return err
		}
		w, err := os.OpenFile(out, os.O_CREATE|os.O_TRUNC|os.O_WRONLY, f.Mode())
		if err != nil {
			rc.Close()
			return err
		}
		// Tick global progress mid-entry so a single multi-GB entry still
		// advances: fraction = (bytes done in prior entries + this entry's
		// counter) / total uncompressed bytes.
		cr := tools.NewCountingReader(rc)
		entryStop := tools.Ticker(ctx, func(p tools.Progress) { emit(p) }, 0,
			func() (float64, int64, int64) {
				cur := done + cr.Count()
				frac := 0.0
				if totalBytes > 0 {
					frac = float64(cur) / float64(totalBytes)
				}
				return frac, cur, totalBytes
			},
			tools.Progress{Level: tools.SeverityInfo, CurrentItem: f.Name})
		n, copyErr := io.Copy(w, cr) //nolint:gosec // size-bounded by archive entry
		entryStop()
		rc.Close()
		w.Close()
		if copyErr != nil {
			return copyErr
		}
		done += n
		frac := 0.0
		if totalBytes > 0 {
			frac = float64(done) / float64(totalBytes)
		}
		emit(tools.Progress{
			Level: tools.SeverityInfo, Message: fmt.Sprintf("[%d/%d] %s", i+1, len(zr.File), f.Name),
			BytesDone: done, BytesTotal: totalBytes, Fraction: frac, CurrentItem: f.Name,
		})
	}
	return nil
}

type tarOpener func(io.Reader) (io.Reader, error)

func plainOpener(r io.Reader) (io.Reader, error) { return r, nil }
func gzipOpener(r io.Reader) (io.Reader, error)  { return gzip.NewReader(r) }
func bzip2Opener(r io.Reader) (io.Reader, error) { return bzip2.NewReader(r), nil }
func xzOpener(r io.Reader) (io.Reader, error)    { return xz.NewReader(r) }
func zstdOpener(r io.Reader) (io.Reader, error) {
	zr, err := zstd.NewReader(r)
	if err != nil {
		return nil, err
	}
	return zr, nil
}

// tarReadBuf is the buffered-reader size used in front of the compressed
// stream. 1 MiB is the sweet spot: large enough to amortise syscall cost on
// linear tar reads, small enough that the buffer doesn't dominate RSS for
// many parallel extractions. Default bufio.NewReader picks 4 KiB which is
// far too small for the multi-MB tar.gz workloads the daemon sees.
const tarReadBuf = 1 << 20

func extractTar(ctx context.Context, req ExtractRequest, emit emitFn, open tarOpener) error {
	f, err := os.Open(req.Source) //nolint:gosec
	if err != nil {
		return err
	}
	defer f.Close()

	// Drive progress off compressed bytes consumed from the file: the total is
	// the on-disk size (always known) and the counter sits below the
	// decompressor, so the fraction advances as the codec pulls input — even
	// through a single multi-GB entry, where a per-entry counter would freeze.
	var totalCompressed int64
	if st, statErr := f.Stat(); statErr == nil {
		totalCompressed = st.Size()
	}
	cr := tools.NewCountingReader(f)
	r, err := open(bufio.NewReaderSize(cr, tarReadBuf))
	if err != nil {
		return err
	}
	stop := tools.Ticker(ctx, func(p tools.Progress) { emit(p) }, 0,
		func() (float64, int64, int64) {
			done := cr.Count()
			frac := 0.0
			if totalCompressed > 0 {
				frac = float64(done) / float64(totalCompressed)
			}
			return frac, done, totalCompressed
		},
		tools.Progress{Level: tools.SeverityInfo})
	defer stop()

	tr := tar.NewReader(r)
	for {
		if err := ctx.Err(); err != nil {
			return err
		}
		h, err := tr.Next()
		if errors.Is(err, io.EOF) {
			return nil
		}
		if err != nil {
			return err
		}
		out, err := safeJoin(req.Destination, h.Name)
		if err != nil {
			return err
		}
		switch h.Typeflag {
		case tar.TypeDir:
			if err := os.MkdirAll(out, os.FileMode(h.Mode)); err != nil { //nolint:gosec
				return err
			}
		case tar.TypeReg:
			if err := os.MkdirAll(filepath.Dir(out), 0o755); err != nil {
				return err
			}
			if !req.Overwrite {
				if _, err := os.Stat(out); err == nil {
					return fmt.Errorf("output exists: %s", out)
				}
			}
			w, err := os.OpenFile(out, os.O_CREATE|os.O_TRUNC|os.O_WRONLY, os.FileMode(h.Mode)) //nolint:gosec
			if err != nil {
				return err
			}
			if _, err := io.Copy(w, tr); err != nil { //nolint:gosec
				w.Close()
				return err
			}
			w.Close()
			// Carry the byte-based fraction on the per-entry event too, so the
			// bar advances deterministically at entry boundaries even between
			// the time-based Ticker firings.
			done := cr.Count()
			frac := 0.0
			if totalCompressed > 0 {
				frac = float64(done) / float64(totalCompressed)
			}
			emit(tools.Progress{Level: tools.SeverityInfo, Message: h.Name, CurrentItem: h.Name,
				BytesDone: done, BytesTotal: totalCompressed, Fraction: frac})
		}
	}
}

// extractStream decompresses a bare stream (notes.txt.gz) into a single file
// in the destination named after the source minus its compression suffix.
func extractStream(ctx context.Context, req ExtractRequest, emit emitFn, open tarOpener) error {
	f, err := os.Open(req.Source) //nolint:gosec
	if err != nil {
		return err
	}
	defer f.Close()
	var total int64
	if st, statErr := f.Stat(); statErr == nil {
		total = st.Size()
	}
	cr := tools.NewCountingReader(f)
	r, err := open(bufio.NewReaderSize(cr, tarReadBuf))
	if err != nil {
		return err
	}
	if c, ok := r.(interface{ Close() }); ok {
		defer c.Close()
	}

	name := filepath.Base(req.Source)
	switch strings.ToLower(filepath.Ext(name)) {
	case ".gz", ".bz2", ".xz", ".zst":
		name = name[:len(name)-len(filepath.Ext(name))]
	default:
		// Sniffed without a known suffix: stripping nothing would make the
		// output collide with (and with Overwrite, truncate) the source.
		name += ".out"
	}
	out := filepath.Join(req.Destination, name)
	if !req.Overwrite {
		if _, err := os.Stat(out); err == nil {
			return fmt.Errorf("output exists: %s", out)
		}
	}
	stop := tools.Ticker(ctx, func(p tools.Progress) { emit(p) }, 0,
		func() (float64, int64, int64) {
			done := cr.Count()
			frac := 0.0
			if total > 0 {
				frac = float64(done) / float64(total)
			}
			return frac, done, total
		},
		tools.Progress{Level: tools.SeverityInfo, CurrentItem: name})
	defer stop()

	w, err := os.OpenFile(out, os.O_CREATE|os.O_TRUNC|os.O_WRONLY, 0o644) //nolint:gosec
	if err != nil {
		return err
	}
	if _, err := io.Copy(w, r); err != nil { //nolint:gosec // user-chosen input
		w.Close()
		return err
	}
	return w.Close()
}

// finalizeSmart moves a Smart extraction out of its staging dir: a single
// top-level entry is lifted straight into parent, otherwise the staging dir
// itself becomes parent/<archive stem>. Either way the name is made unique.
func finalizeSmart(staging, parent, source string) (string, error) {
	entries, err := os.ReadDir(staging)
	if err != nil {
		return "", err
	}
	from := staging
	stem, _ := tools.SplitOutputExt(filepath.Base(source))
	want := filepath.Join(parent, stem)
	if len(entries) == 1 {
		from = filepath.Join(staging, entries[0].Name())
		want = filepath.Join(parent, entries[0].Name())
	} else if err := os.Chmod(staging, 0o755); err != nil { // MkdirTemp makes it 0700
		return "", err
	}
	final, err := tools.NextUniquePath(want)
	if err != nil {
		return "", err
	}
	return final, os.Rename(from, final)
}

// ---- shell-out (rar / 7z) ---------------------------------------------------

func extractViaBinary(ctx context.Context, name string, baseArgs []string, source, dest, password string, emit emitFn) error {
	r := sysdep.Lookup(name)
	if !r.Found {
		return &tools.Error{
			Code:    tools.CodeMissingBinary,
			Message: fmt.Sprintf("%s not found on PATH", name),
			Detail:  fmt.Sprintf("install hint: %s", r.Tool.InstallHint["linux"]),
		}
	}
	args := append([]string{}, baseArgs...)
	if password != "" {
		args = append(args, "-p"+password)
	}
	args = append(args, source, outputDirFlag(name, dest))

	cmd := exec.CommandContext(ctx, r.UsedAlias, args...) //nolint:gosec
	stdout, err := cmd.StdoutPipe()
	if err != nil {
		return err
	}
	cmd.Stderr = cmd.Stdout
	if err := cmd.Start(); err != nil {
		return err
	}

	// unrar/7z don't report parseable progress, so animate an ETA estimate
	// from the archive's on-disk size while the binary runs. The terminal
	// Completed event (emitted by the caller) snaps the bar to 100%.
	var size int64
	if st, statErr := os.Stat(source); statErr == nil {
		size = st.Size()
	}
	stop := tools.RunEstimator(ctx, func(p tools.Progress) { emit(p) },
		tools.Estimator{Tool: "archive", Action: "extract-" + name, InputSize: size, Start: time.Now()},
		tools.Progress{Level: tools.SeverityInfo})
	defer stop()

	scanner := bufio.NewScanner(stdout)
	for scanner.Scan() {
		emit(tools.Progress{Level: tools.SeverityInfo, Message: scanner.Text()})
	}
	return cmd.Wait()
}

// outputDirFlag formats the output-directory CLI argument for each extractor
// binary. 7z accepts `-o<dir>` as one token, but unrar interprets `-o` as the
// overwrite-mode switch (-o+ / -o- / -or) and rejects `-o<path>` with
// "Unknown option: o<path>" — its dedicated output-path switch is `-op<dir>`.
// The mismatch silently turned every GUI extract into "MkdirAll the dest dir,
// then immediately fail" until this was fixed.
func outputDirFlag(binary, dest string) string {
	if binary == "unrar" {
		return "-op" + dest
	}
	return "-o" + dest
}

// safeJoin prevents Zip-Slip by ensuring the joined path stays under base.
func safeJoin(base, name string) (string, error) {
	clean := filepath.Clean(name)
	if strings.HasPrefix(clean, "..") || strings.Contains(clean, "/../") || filepath.IsAbs(clean) {
		return "", fmt.Errorf("unsafe entry path: %s", name)
	}
	return filepath.Join(base, clean), nil
}
