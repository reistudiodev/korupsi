const PER_KG: Record<string, number> = {
  local: 150,
  domestic: 300,
  asia: 900,
  europe: 1200,
  americas: 1400,
};

export function shippingCost(zone: string, kg: number): number {
  const perKg = PER_KG[zone];
  if (perKg === undefined) throw new Error(`unknown zone: ${zone}`);
  return Math.ceil(kg) * perKg;
}
