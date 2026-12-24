export function discountPercent(total: number, member: boolean): number {
  const base = total > 100 ? 10 : 0;
  if (member) {
    return base + 5;
  }
  return base;
}
