package runsdomain

// ReviewWork names the review a review or guided run works from: its id and the revision the caller saw (zero
// for none).
type ReviewWork struct {
	ReviewID       string
	ReviewRevision float64
}
