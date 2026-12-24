package telemetry

import "context"

// Port is where an installation's telemetry goes. Export never fails or waits for work.
type Port interface {
	// Enabled reports whether data is exported at all; a disabled installation sends and queries nothing.
	Enabled() bool
	// Region is the AWS Region data goes to, empty when nothing is exported.
	Region() string
	// Emit queues data for export; it never fails and never waits for the provider.
	Emit(batch Batch)
	// Flush sends what is queued; failures are dropped after finite retries, never surfaced to work.
	Flush()
	// Query runs one instant PromQL query that answers a single scalar.
	Query(ctx context.Context, promql string) Value
}

var _ Port = (*CloudWatch)(nil)

// DisabledReason is why every value of an installation that exports nothing is unknown.
const DisabledReason = "CloudWatch 원격 측정이 구성되지 않았습니다."

// Disabled is an installation that exports nothing: every dashboard value is unknown.
type Disabled struct{}

var _ Port = Disabled{}

func (Disabled) Enabled() bool                       { return false }
func (Disabled) Region() string                      { return "" }
func (Disabled) Emit(Batch)                          {}
func (Disabled) Flush()                              {}
func (Disabled) Query(context.Context, string) Value { return Value{Reason: DisabledReason} }

// Namespaced is a port that knows the installation namespace its metrics carry as `service.namespace`.
type Namespaced interface {
	Namespace() string
}

var _ Namespaced = (*CloudWatch)(nil)

// NamespaceOf is the namespace the port's metrics carry, empty when it does not say.
func NamespaceOf(port Port) string {
	if namespaced, ok := port.(Namespaced); ok {
		return namespaced.Namespace()
	}
	return ""
}
