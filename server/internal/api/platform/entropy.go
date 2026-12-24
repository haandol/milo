package platform

import (
	"crypto/rand"
	"encoding/hex"
	"errors"
	"io"
	"os"
	goruntime "runtime"
)

// ErrEntropySize is a request for no entropy or for more than 65536 bytes at once.
var ErrEntropySize = errors.New("invalid entropy size")

// ErrNoKernelEntropy is a kernel entropy source that stopped answering.
var ErrNoKernelEntropy = errors.New("kernel entropy unavailable")

// The kernel source and whether to read it; tests replace them.
var (
	kernelEntropy = func() (io.ReadCloser, error) { return os.Open("/dev/urandom") }
	readKernel    = goruntime.GOOS == "linux"
)

// RandomBytes answers size (1 to 65536) bytes of fresh entropy. An AgentCore runtime can restore a process's
// random state from a snapshot without reseeding it, so on Linux each call reads the kernel's source anew, after a
// snapshot restore too, and fails rather than answer partly filled bytes. Other platforms keep the standard
// generator for local development.
func RandomBytes(size int) ([]byte, error) {
	if size < 1 || size > 65_536 {
		return nil, ErrEntropySize
	}
	bytes := make([]byte, size)
	if !readKernel {
		_, err := rand.Read(bytes)
		return bytes, err
	}
	source, err := kernelEntropy()
	if err != nil {
		return nil, err
	}
	defer source.Close()
	for offset := 0; offset < size; {
		count, err := source.Read(bytes[offset:])
		if count == 0 {
			if err == nil || errors.Is(err, io.EOF) {
				err = ErrNoKernelEntropy
			}
			return nil, err
		}
		offset += count
	}
	return bytes, nil
}

// RandomUUID is a version 4 UUID from RandomBytes, in the lowercase 8-4-4-4-12 form.
func RandomUUID() (string, error) {
	bytes, err := RandomBytes(16)
	if err != nil {
		return "", err
	}
	bytes[6] = bytes[6]&0x0f | 0x40
	bytes[8] = bytes[8]&0x3f | 0x80
	text := hex.EncodeToString(bytes)
	return text[0:8] + "-" + text[8:12] + "-" + text[12:16] + "-" + text[16:20] + "-" + text[20:], nil
}
