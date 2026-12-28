package factory

import cstore "github.com/haandol/milo/server/internal/contract/store"

// CheckExclusions are why a verified check is left out of the definition Milo registers, in the contract's
// order: its tool could not be installed or found, it needs the network or an external service, it failed, or
// it did not end in time.
var CheckExclusions = []cstore.FactoryCheckVerificationReason{cstore.ToolMissing, cstore.Network,
	cstore.FactoryCheckVerificationReasonFailed, cstore.FactoryCheckVerificationReasonTimedOut}

// CheckExclusionLabels are how each exclusion reads in the candidate definition and on a management screen.
var CheckExclusionLabels = map[cstore.FactoryCheckVerificationReason]string{
	cstore.ToolMissing: "도구 없음",
	cstore.Network:     "네트워크·외부 서비스 필요",
	cstore.FactoryCheckVerificationReasonFailed:   "실패",
	cstore.FactoryCheckVerificationReasonTimedOut: "시간 초과",
}
