package server

import (
	"regexp"
	"strings"
	"unicode"
)

var reservedNameRE = regexp.MustCompile(`(?i)^(con|prn|aux|nul|com[0-9¹²³]|lpt[0-9¹²³])\s*(\.|$)`)

// checkEntries 確認一個目標的檔案清單能在 Windows、Linux 與 Android 上還原。
func checkEntries(kind string, entries []fileEntry) error {
	if kind == "file" {
		if len(entries) > 1 || (len(entries) == 1 && entries[0].Path != ".") {
			return invalid("kind=file 的目標最多一個檔案，且 path 必須為 \".\"")
		}
		return nil
	}
	const dir, file = 1, 2
	seen := make(map[string]int, len(entries))
	for _, e := range entries {
		if err := checkPath(e.Path); err != nil {
			return err
		}
		folded := strings.ToLower(e.Path)
		if seen[folded] != 0 {
			return invalid("路徑 %q 與另一個項目重複，或只差大小寫", e.Path)
		}
		seen[folded] = file
		for i := strings.LastIndexByte(folded, '/'); i > 0; i = strings.LastIndexByte(folded[:i], '/') {
			if seen[folded[:i]] == file {
				return invalid("路徑 %q 的上層同時是一個檔案", e.Path)
			}
			seen[folded[:i]] = dir
		}
	}
	return nil
}

func checkPath(p string) error {
	if err := checkText("path", p, 1, 1024); err != nil {
		return err
	}
	for i, seg := range strings.Split(p, "/") {
		switch {
		case seg == "" || seg == "." || seg == "..":
			return invalid("路徑 %q 不是正規的相對路徑", p)
		case strings.ContainsAny(seg, `\<>:"|?*`) || strings.ContainsFunc(seg, unicode.IsControl):
			return invalid("路徑 %q 含有無法跨平台使用的字元", p)
		case strings.HasSuffix(seg, " ") || strings.HasSuffix(seg, "."):
			return invalid("路徑 %q 有以空白或 . 結尾的名稱", p)
		case reservedNameRE.MatchString(seg):
			return invalid("路徑 %q 含有 Windows 保留名稱", p)
		case len(seg) > 255:
			return invalid("路徑 %q 有過長的名稱", p)
		case i == 0 && strings.EqualFold(seg, ".savehub"):
			return invalid("不可同步 .savehub 內的檔案")
		}
	}
	return nil
}
