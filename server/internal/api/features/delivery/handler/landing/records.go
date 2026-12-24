package landing

import (
	"errors"
	"slices"

	deliveryhandler "github.com/haandol/milo/server/internal/api/features/delivery/handler"
	"github.com/haandol/milo/server/internal/domain"
)

// The records landing reads and writes, as the delivery service keeps them: the contract value the rules read
// and the JSON object in the stored key order a write starts from.
type (
	Pull = deliveryhandler.Pull
	Run  = deliveryhandler.Run
)

func fail(code domain.Code) error { return domain.NewError(code) }

// check fails with the category unless the condition holds, as core's invariant does.
func check(condition bool, code domain.Code) error {
	if condition {
		return nil
	}
	return fail(code)
}

// codeOf is the public code of a failure, "" for one that is no domain error.
func codeOf(err error) domain.Code {
	var public *domain.Error
	if errors.As(err, &public) {
		return public.Code
	}
	return ""
}

// lastOf is the last n items of list, as list.slice(-n) gives.
func lastOf(list []string, n int) []string {
	if len(list) > n {
		return slices.Clone(list[len(list)-n:])
	}
	return list
}
