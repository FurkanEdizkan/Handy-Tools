//go:build wails

package main

import (
	"context"
	"fmt"
	"os"
	"os/exec"
	"path/filepath"
	"runtime"

	wailsrt "github.com/wailsapp/wails/v2/pkg/runtime"
)

// App is bound into the Wails frontend so its exported methods are callable
// from JavaScript as window.go.main.App.<Method>. The web-side wrapper that
// feature-detects these is web/src/lib/native.ts (#81).
type App struct {
	ctx context.Context
	// initial holds the files the app was launched with ("Open with"),
	// handed to the frontend once via InitialFiles.
	initial []string
}

func newApp() *App { return &App{initial: existingFiles(os.Args[1:], "")} }

// startup captures the Wails runtime context, which every binding below needs.
func (a *App) startup(ctx context.Context) {
	a.ctx = ctx
	wailsrt.OnFileDrop(ctx, func(_, _ int, paths []string) { a.openFiles(existingFiles(paths, "")) })
}

// openFiles forwards files dropped on the window or opened via a second
// launch to the frontend, which routes them (see web/src/lib/stores/openfiles.ts).
func (a *App) openFiles(files []string) {
	if len(files) > 0 && a.ctx != nil {
		wailsrt.WindowUnminimise(a.ctx)
		wailsrt.WindowShow(a.ctx)
		wailsrt.EventsEmit(a.ctx, "handy:open-files", files)
	}
}

// InitialFiles returns the files passed on the command line at launch, once.
// The frontend asks for them after mounting, since an event emitted before
// it subscribes would be lost.
func (a *App) InitialFiles() []string {
	files := a.initial
	a.initial = nil
	return files
}

// existingFiles keeps the args that are regular files, as absolute paths;
// flags and anything else on argv are dropped. Relative args resolve against
// cwd (a second instance's working directory), or ours when cwd is "".
func existingFiles(args []string, cwd string) []string {
	var files []string
	for _, p := range args {
		if cwd != "" && !filepath.IsAbs(p) {
			p = filepath.Join(cwd, p)
		}
		if info, err := os.Stat(p); err == nil && info.Mode().IsRegular() {
			if abs, err := filepath.Abs(p); err == nil {
				files = append(files, abs)
			}
		}
	}
	return files
}

// PickFiles opens a native multi-file picker and returns the chosen absolute
// paths. The slice is empty when the user cancels.
func (a *App) PickFiles() ([]string, error) {
	return wailsrt.OpenMultipleFilesDialog(a.ctx, wailsrt.OpenDialogOptions{
		Title: "Select files",
	})
}

// PickFolder opens a native directory picker and returns the chosen absolute
// path. The string is empty when the user cancels.
func (a *App) PickFolder() (string, error) {
	return wailsrt.OpenDirectoryDialog(a.ctx, wailsrt.OpenDialogOptions{
		Title: "Select a folder",
	})
}

// Reveal opens the host's file manager showing path (the output of a finished
// job). On Linux the containing folder is opened; macOS/Windows select the
// file itself.
func (a *App) Reveal(path string) error {
	var cmd *exec.Cmd
	switch runtime.GOOS {
	case "darwin":
		cmd = exec.Command("open", "-R", path)
	case "windows":
		cmd = exec.Command("explorer", "/select,"+path)
	default:
		cmd = exec.Command("xdg-open", filepath.Dir(path))
	}
	if err := cmd.Start(); err != nil {
		return fmt.Errorf("reveal %s: %w", path, err)
	}
	return nil
}
