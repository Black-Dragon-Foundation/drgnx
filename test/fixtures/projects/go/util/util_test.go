package util

import (
	"os"
	"testing"
)

func TestOne(t *testing.T) {
	if One() != 1 {
		t.Fatal("one is not one")
	}
	// Red when the run sets FIXTURE_RED=1.
	if os.Getenv("FIXTURE_RED") != "" {
		t.Fatal("red on request")
	}
}
