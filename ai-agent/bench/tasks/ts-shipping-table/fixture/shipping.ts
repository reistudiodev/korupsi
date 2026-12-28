/** Shipping cost in cents for a zone and weight (kg, rounded up). */
export function shippingCost(zone: string, kg: number): number {
  const units = Math.ceil(kg);
  let perKg: number;
  if (zone === "local") {
    perKg = 150;
  } else if (zone === "domestic") {
    perKg = 300;
  } else if (zone === "asia") {
    perKg = 900;
  } else if (zone === "europe") {
    perKg = 1200;
  } else if (zone === "americas") {
    perKg = 1400;
  } else {
    throw new Error(`unknown zone: ${zone}`);
  }
  return units * perKg;
}
