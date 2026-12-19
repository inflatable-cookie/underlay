import { goto } from "$app/navigation";

export function defaultNavigate(href: string): Promise<void> {
	return goto(href);
}
